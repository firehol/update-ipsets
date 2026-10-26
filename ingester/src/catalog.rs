//! The ingester's retained subset of the existing YAML catalog.
use iprange_livedb::FeedName;
use serde::{Deserialize, Deserializer};
use std::{
    collections::BTreeMap,
    fmt, fs,
    path::{Path, PathBuf},
};

#[derive(Debug, Default)]
pub struct Catalog {
    pub sources: BTreeMap<FeedName, Source>,
    pub merges: BTreeMap<FeedName, Merge>,
}

#[derive(Debug, PartialEq)]
pub struct Source {
    pub url: Option<String>,
    /// Minutes; zero means run once. Missing values remain unspecified.
    pub frequency: Option<u64>,
    pub history: Vec<u64>,
    pub processor: Vec<ProcessorStep>,
    pub ipv: Option<String>,
}

#[derive(Deserialize)]
struct RawSource {
    url: Option<String>,
    frequency: Option<u64>,
    #[serde(default)]
    history: Vec<u64>,
    #[serde(default)]
    processor: Vec<RawStep>,
    ipv: Option<String>,
}

#[derive(Debug, Deserialize, PartialEq)]
pub struct Merge {
    pub frequency: Option<u64>,
    #[serde(default)]
    pub history: Vec<u64>,
    pub ipv: Option<String>,
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
}

#[derive(Debug, PartialEq)]
pub struct ProcessorStep {
    pub name: String,
    pub args: BTreeMap<String, String>,
}

// Spans preserve scalar spelling because deserialize_any infers numbers/bools.
// Named arguments and shorthand use the same conversion, including aliases.
#[derive(Debug)]
enum Args {
    Named(BTreeMap<String, serde_saphyr::Spanned<Args>>),
    Scalar(String),
    Lexical,
    Null,
}
impl<'de> Deserialize<'de> for Args {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Args;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("scalar or argument mapping")
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Args, E> {
                Ok(Args::Scalar(v.into()))
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<Args, E> {
                Ok(Args::Null)
            }
            fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Args, E> {
                Ok(Args::Lexical)
            }
            fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Args, E> {
                Ok(Args::Lexical)
            }
            fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Args, E> {
                Ok(Args::Lexical)
            }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Args, E> {
                Ok(Args::Lexical)
            }
            fn visit_map<M: serde::de::MapAccess<'de>>(self, map: M) -> Result<Args, M::Error> {
                BTreeMap::deserialize(serde::de::value::MapAccessDeserializer::new(map))
                    .map(Args::Named)
            }
        }
        de.deserialize_any(Visitor)
    }
}
#[derive(Debug)]
struct RawStep {
    name: String,
    args: Option<serde_saphyr::Spanned<Args>>,
}
impl<'de> Deserialize<'de> for RawStep {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = RawStep;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("processor name or one-key mapping")
            }
            fn visit_str<E: serde::de::Error>(self, name: &str) -> Result<RawStep, E> {
                Ok(RawStep {
                    name: name.into(),
                    args: None,
                })
            }
            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<RawStep, M::Error> {
                let (name, args) = map
                    .next_entry()?
                    .ok_or_else(|| serde::de::Error::custom("empty processor mapping"))?;
                if map.next_key::<serde::de::IgnoredAny>()?.is_some() {
                    return Err(serde::de::Error::custom(
                        "processor mapping must have one key",
                    ));
                }
                Ok(RawStep {
                    name,
                    args: Some(args),
                })
            }
        }
        de.deserialize_any(Visitor)
    }
}
fn scalar_text(
    arg: serde_saphyr::Spanned<Args>,
    text: &str,
    path: &Path,
) -> Result<String, CatalogError> {
    match arg.value {
        Args::Scalar(value) => Ok(value),
        Args::Named(_) => Err(error(path, "processor arguments must be scalars")),
        Args::Lexical | Args::Null => {
            let is_null = matches!(arg.value, Args::Null);
            let span = arg.defined.span();
            let literal = span
                .byte_offset()
                .zip(span.byte_len())
                .and_then(|(start, len)| text.get(start as usize..(start + len) as usize))
                .ok_or_else(|| error(path, "missing processor scalar location"))?;
            match serde_saphyr::from_str::<String>(literal) {
                Ok(value) => Ok(value),
                Err(_) if is_null => Ok(literal.into()),
                Err(_) => Err(error(path, "invalid processor scalar")),
            }
        }
    }
}
impl RawStep {
    fn finish(self, text: &str, path: &Path) -> Result<ProcessorStep, CatalogError> {
        let args = match self.args {
            None => BTreeMap::new(),
            Some(arg) => match arg.value {
                Args::Named(args) => args
                    .into_iter()
                    .map(|(key, value)| scalar_text(value, text, path).map(|value| (key, value)))
                    .collect::<Result<_, _>>()?,
                _ => BTreeMap::from([("value".into(), scalar_text(arg, text, path)?)]),
            },
        };
        Ok(ProcessorStep {
            name: self.name,
            args,
        })
    }
}

#[derive(Debug)]
pub struct CatalogError {
    pub path: PathBuf,
    pub reason: &'static str,
}
impl fmt::Display for CatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.reason)
    }
}
impl std::error::Error for CatalogError {}
fn error(path: &Path, reason: &'static str) -> CatalogError {
    CatalogError {
        path: path.to_owned(),
        reason,
    }
}

/// Reads only sources/ and merges/. Runtime configuration is never opened.
/// Sorted later files replace an entire same-named entry, as in the Go loader.
pub fn load(root: &Path) -> Result<Catalog, CatalogError> {
    let mut catalog = Catalog::default();
    let mut paths = Vec::new();
    for kind in ["sources", "merges"] {
        collect(&root.join(kind), &mut paths)?;
    }
    paths.sort();
    for path in paths {
        let text = fs::read_to_string(&path)
            .map_err(|_| error(&path, "cannot read UTF-8 catalog file"))?;
        #[derive(Deserialize)]
        struct Document {
            sources: Option<BTreeMap<String, RawSource>>,
            merges: Option<BTreeMap<String, Merge>>,
        }
        let doc: Document = serde_saphyr::from_str(&text)
            .map_err(|_| error(&path, "invalid catalog YAML or field type"))?;
        if doc.sources.is_none() && doc.merges.is_none() {
            return Err(error(&path, "missing sources or merges section"));
        }
        for (name, source) in doc.sources.unwrap_or_default() {
            let processor = source
                .processor
                .into_iter()
                .map(|step| step.finish(&text, &path))
                .collect::<Result<_, _>>()?;
            let source = Source {
                url: source.url,
                frequency: source.frequency,
                history: source.history,
                processor,
                ipv: source.ipv,
            };
            catalog.sources.insert(validate_name(&path, &name)?, source);
        }
        for (name, merge) in doc.merges.unwrap_or_default() {
            let name = validate_name(&path, &name)?;
            for parent in merge.sources.iter().chain(&merge.exclude) {
                validate_name(&path, parent)?;
            }
            catalog.merges.insert(name, merge);
        }
    }
    Ok(catalog)
}
fn validate_name(path: &Path, name: &str) -> Result<FeedName, CatalogError> {
    FeedName::new(name).map_err(|_| error(path, "invalid SDK feed name"))
}
fn collect(directory: &Path, paths: &mut Vec<PathBuf>) -> Result<(), CatalogError> {
    let entries =
        fs::read_dir(directory).map_err(|_| error(directory, "cannot read catalog directory"))?;
    for entry in entries {
        let entry = entry.map_err(|_| error(directory, "cannot read directory entry"))?;
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        let kind = entry
            .file_type()
            .map_err(|_| error(&path, "cannot inspect catalog entry"))?;
        if kind.is_dir() {
            collect(&path, paths)?;
        } else if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml"))
        {
            if !kind.is_file() {
                return Err(error(&path, "catalog YAML must be a regular file"));
            }
            paths.push(path);
        }
    }
    Ok(())
}

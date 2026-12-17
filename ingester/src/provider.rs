//! Typed provider imports, independent of ordinary threat-feed membership.
use serde::{Deserialize, Serialize};
use std::io;
#[allow(unsafe_code)]
mod mmdb;

pub const MAX_DECODED: u64 = 2 * 1024 * 1024 * 1024;
pub const MAX_RECORD: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Family {
    Ipv4,
    Ipv6,
    Both,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub family: Family,
    pub url: String,
    pub format: String,
}

pub fn is_provider(source: &crate::catalog::Source) -> bool {
    source
        .roles
        .iter()
        .any(|r| matches!(r.as_str(), "asn" | "geoip"))
}

pub fn validate(source: &crate::catalog::Source) -> io::Result<()> {
    if !is_provider(source) {
        return if source.provider_inputs.is_empty() {
            Ok(())
        } else {
            Err(io::Error::other("provider inputs require a provider role"))
        };
    }
    if source
        .roles
        .iter()
        .filter(|r| matches!(r.as_str(), "asn" | "geoip"))
        .count()
        != 1
    {
        return Err(io::Error::other(
            "provider requires exactly one mapping role",
        ));
    }
    if source.provider_inputs.len() > 2 {
        return Err(io::Error::other(
            "provider requires at most two family inputs",
        ));
    }
    let mut families = 0;
    for input in &source.provider_inputs {
        let bits = match input.family {
            Family::Ipv4 => 1,
            Family::Ipv6 => 2,
            Family::Both => 3,
        };
        if families & bits != 0 {
            return Err(io::Error::other("duplicate provider input family"));
        }
        families |= bits;
        if input.family == Family::Both && input.format == "ip2location_country_zip" {
            return Err(io::Error::other(
                "numeric IP2Location components require an explicit address family",
            ));
        }
        validate_format(&input.format, source.roles.iter().any(|r| r == "asn"))?;
        if !(input.url.starts_with("https://") || input.url.starts_with("http://")) {
            return Err(io::Error::other("provider input requires HTTP URL"));
        }
    }
    if source.provider_inputs.is_empty() {
        if source
            .url
            .as_ref()
            .is_some_and(|url| !url.starts_with("https://") && !url.starts_with("http://"))
        {
            return Err(io::Error::other("provider input requires HTTP URL"));
        }
        if let Some(format) = &source.format {
            validate_format(format, source.roles.iter().any(|r| r == "asn"))?;
        }
    }
    Ok(())
}
fn validate_format(format: &str, asn: bool) -> io::Result<()> {
    let valid = if asn {
        matches!(
            format,
            "caida_prefix2as"
                | "iptoasn_combined_tsv"
                | "dbip_asn_lite_mmdb"
                | "maxmind_asn_mmdb_tar_gz"
        )
    } else {
        matches!(
            format,
            "dbip_country_csv"
                | "maxmind_country_csv"
                | "ip2location_country_zip"
                | "ipdeny_country_tar_gz"
                | "ipip_country_zip"
        )
    };
    if valid {
        Ok(())
    } else {
        Err(io::Error::other("unsupported provider format for role"))
    }
}

mod decode;
mod records;
fn invalid(reason: &'static str) -> io::Error {
    crate::extract::invalid_body(reason)
}

mod build;
mod bundle;

mod publish;
pub use publish::{current, open, Manifest, Metadata, Reader};
pub use records::Label;

mod acquisition;
pub(crate) use acquisition::matches_source;
pub use acquisition::{import_files, ingest, Error, Outcome};
mod recovery;
pub use recovery::recover;

mod verify;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod limits;
#[cfg(test)]
mod parity;

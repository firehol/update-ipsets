//! Keep per-feed journals until the shared membership generation is durable.
use super::*;

struct Prepared {
    paths: Paths,
    intent: Intent,
    journal: Journal,
}

#[derive(Default)]
pub(crate) struct Batch(Vec<Prepared>);

fn manifest(root: &Root) -> PathBuf {
    root.path().join("state/central/batch.json")
}

impl Batch {
    pub(crate) fn stage(&mut self, root: &Root, feed: FeedName, source: &Source) -> io::Result<()> {
        let paths = Paths::new(root, feed)?;
        let intent = source_intent(root, &paths, source)?;
        let journal = prepare_intent(root, &paths, &intent, &mut io::sink())?;
        self.0.push(Prepared {
            paths,
            intent,
            journal,
        });
        Ok(())
    }

    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    pub(crate) fn publish(&mut self, root: &Root) -> io::Result<()> {
        if self.len() > 1 {
            let path = manifest(root);
            if path.try_exists()? {
                return Err(io::Error::other("central batch needs recovery"));
            }
            let identities: Vec<_> = self.0.iter().map(|p| &p.intent.id).collect();
            files::json(&path, &identities)?;
            checkpoint("batch.prepared");
        }
        self.complete(root)
    }

    fn complete(&mut self, root: &Root) -> io::Result<()> {
        let entries: Vec<_> = self.0.iter().map(|p| (&p.paths, &p.journal)).collect();
        workflow::central(&entries)?;
        checkpoint("batch.published");
        if self.len() > 1 {
            files::remove(&manifest(root))?;
        }
        for p in self.0.drain(..) {
            finish_intent(root, &p.paths, &p.intent, p.journal)?;
        }
        Ok(())
    }
}

pub(super) fn recover(root: &Root, diagnostics: &mut impl Write) -> io::Result<()> {
    let path = manifest(root);
    if !path.try_exists()? {
        return Ok(());
    }
    let ids: Vec<Identity> = files::read_json(&path)?;
    if ids.len() < 2 {
        return Err(io::Error::other("incomplete central batch"));
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut batch = Batch::default();
    for id in ids {
        let name = sdk::check(FeedName::new(&id.feed))?;
        let paths = Paths::new(root, name)?;
        let intent: Intent = files::read_json(&paths.apply.join("intent.json"))?;
        if intent.id != id || intent.parent.is_some() || intent.derived || !seen.insert(name) {
            return Err(io::Error::other("invalid central batch identity"));
        }
        let journal = prepare_intent(root, &paths, &intent, diagnostics)?;
        batch.0.push(Prepared {
            paths,
            intent,
            journal,
        });
    }
    batch.complete(root)
}

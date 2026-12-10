//! Duplicate page content database: maps an MD5 digest of a (normalized) page
//! body to the first URL seen with it.
//!
//! On disk this is an LMDB environment (DIR/dupes_db), opened without fsync for
//! speed, in the same layout as earlier grab-site versions used.

use std::collections::HashMap;
use std::path::Path;

use heed::types::Bytes;
use heed::{Database, Env, EnvFlags, EnvOpenOptions};

pub trait Dupes: Send + Sync {
    fn get_old_url(&self, digest: &[u8]) -> anyhow::Result<Option<String>>;
    fn set_old_url(&self, digest: &[u8], url: &str) -> anyhow::Result<()>;
}

pub struct DupesOnDisk {
    env: Env,
    db: Database<Bytes, Bytes>,
}

impl DupesOnDisk {
    pub fn open(path: &Path) -> anyhow::Result<DupesOnDisk> {
        // LMDB uses a directory by default; if the path is an existing file,
        // open it as a single-file environment instead of failing.
        let single_file = path.is_file();
        if !single_file {
            std::fs::create_dir_all(path)?;
        }
        let mut flags = EnvFlags::NO_SYNC | EnvFlags::NO_META_SYNC;
        if single_file {
            flags |= EnvFlags::NO_SUB_DIR;
        }
        // Try 1TB, 2GB, 1GB, 512MB, 256MB, 128MB, then give up. A map this big
        // is only address space; 32-bit systems need it smaller.
        let sizes: [u64; 6] = [
            1 << 40,
            (1 << 31) - 1,
            (1 << 30) - 1,
            (1 << 29) - 1,
            (1 << 28) - 1,
            (1 << 27) - 1,
        ];
        let mut last_error = None;
        for size in sizes {
            let Ok(size) = usize::try_from(size) else {
                continue;
            };
            let mut options = EnvOpenOptions::new();
            options.map_size(size);
            // SAFETY: NO_SYNC and NO_META_SYNC only trade durability on power
            // loss for speed; the README says to delete dupes_db after a crash.
            unsafe { options.flags(flags) };
            // SAFETY: grab-site opens each crawl's dupes_db once per process,
            // and two crawls never share a directory.
            match unsafe { options.open(path) } {
                Ok(env) => {
                    log::debug!("Opened lmdb db with map_size={size}");
                    let mut wtxn = env.write_txn()?;
                    let db = env.create_database(&mut wtxn, None)?;
                    wtxn.commit()?;
                    return Ok(DupesOnDisk { env, db });
                }
                Err(e) => last_error = Some(e),
            }
        }
        Err(last_error
            .map(anyhow::Error::from)
            .unwrap_or_else(|| anyhow::anyhow!("cannot open {}", path.display())))
    }
}

impl Dupes for DupesOnDisk {
    fn get_old_url(&self, digest: &[u8]) -> anyhow::Result<Option<String>> {
        let rtxn = self.env.read_txn()?;
        Ok(self
            .db
            .get(&rtxn, digest)?
            .map(|v| String::from_utf8_lossy(v).into_owned()))
    }

    fn set_old_url(&self, digest: &[u8], url: &str) -> anyhow::Result<()> {
        let mut wtxn = self.env.write_txn()?;
        self.db.put(&mut wtxn, digest, url.as_bytes())?;
        wtxn.commit()?;
        Ok(())
    }
}

#[derive(Default)]
pub struct DupesInMemory {
    digests: std::sync::Mutex<HashMap<Vec<u8>, String>>,
}

impl Dupes for DupesInMemory {
    fn get_old_url(&self, digest: &[u8]) -> anyhow::Result<Option<String>> {
        Ok(self.digests.lock().unwrap().get(digest).cloned())
    }

    fn set_old_url(&self, digest: &[u8], url: &str) -> anyhow::Result<()> {
        self.digests
            .lock()
            .unwrap()
            .insert(digest.to_vec(), url.to_string());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exercise(d: &dyn Dupes) {
        assert_eq!(d.get_old_url(b"unknown").unwrap(), None);
        d.set_old_url(b"k1", "http://a/").unwrap();
        d.set_old_url(b"k2", "http://b/").unwrap();
        assert_eq!(d.get_old_url(b"k1").unwrap().as_deref(), Some("http://a/"));
        d.set_old_url(b"k1", "http://c/").unwrap();
        assert_eq!(d.get_old_url(b"k1").unwrap().as_deref(), Some("http://c/"));
        assert_eq!(d.get_old_url(b"k2").unwrap().as_deref(), Some("http://b/"));
    }

    #[test]
    fn in_memory() {
        exercise(&DupesInMemory::default());
    }

    #[test]
    fn on_disk_roundtrip_and_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dupes_db");
        {
            let d = DupesOnDisk::open(&path).unwrap();
            exercise(&d);
        }
        let d = DupesOnDisk::open(&path).unwrap();
        assert_eq!(d.get_old_url(b"k2").unwrap().as_deref(), Some("http://b/"));
    }
}

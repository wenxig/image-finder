use super::{Fingerprint, SIDE};
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    env,
    error::Error,
    fs,
    path::{Path, PathBuf},
};

/// Bump the database filename whenever decoding or fingerprint semantics change.
pub fn open(filename: &str) -> Result<Connection, Box<dyn Error>> {
    let root = env::var_os("IMAGE_FINDER_CACHE_DIR")
        .map(PathBuf::from)
        .or_else(|| dirs::cache_dir().map(|p| p.join("image-finder")))
        .ok_or("cache directory unavailable")?;
    fs::create_dir_all(&root)?;
    let db = Connection::open(root.join(filename))?;
    db.execute_batch(
        "PRAGMA journal_mode=WAL;
        CREATE TABLE IF NOT EXISTS fingerprints (
            path BLOB PRIMARY KEY, stamp BLOB NOT NULL, aspect REAL NOT NULL, pixels BLOB NOT NULL
        ) WITHOUT ROWID;",
    )?;
    Ok(db)
}

pub fn stamp(path: &Path) -> Option<Vec<u8>> {
    metadata_stamp(path, true)
}

// Unlinking a sibling hard link changes ctime on Unix, including during a batch.
pub fn review_stamp(path: &Path) -> Option<Vec<u8>> {
    metadata_stamp(path, false)
}

fn metadata_stamp(path: &Path, include_change_time: bool) -> Option<Vec<u8>> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    #[cfg(unix)]
    let fields = {
        use std::os::unix::fs::MetadataExt;
        [
            meta.dev(),
            meta.ino(),
            meta.len(),
            meta.mtime() as u64,
            meta.mtime_nsec() as u64,
            if include_change_time {
                meta.ctime() as u64
            } else {
                0
            },
            if include_change_time {
                meta.ctime_nsec() as u64
            } else {
                0
            },
        ]
    };
    #[cfg(not(unix))]
    let fields = {
        let _ = include_change_time;
        let modified = meta
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        let created = meta
            .created()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        [
            meta.len(),
            modified.as_secs(),
            modified.subsec_nanos() as u64,
            created.as_secs(),
            created.subsec_nanos() as u64,
        ]
    };
    Some(fields.into_iter().flat_map(u64::to_le_bytes).collect())
}

fn lookup(
    db: &Connection,
    path: &Path,
    stamp: &[u8],
    rows: u32,
) -> rusqlite::Result<Option<Fingerprint>> {
    db.prepare_cached("SELECT aspect, pixels FROM fingerprints WHERE path=?1 AND stamp=?2")?
        .query_row(params![path.as_os_str().as_encoded_bytes(), stamp], |row| {
            Ok(Fingerprint {
                aspect: row.get(0)?,
                pixels: row.get(1)?,
            })
        })
        .optional()
        .map(|f| {
            f.filter(|f| {
                f.pixels.len() == (SIDE * rows * 3) as usize
                    && f.aspect.is_finite()
                    && f.aspect > 0.0
            })
        })
}

fn save(db: &Connection, path: &Path, stamp: &[u8], f: &Fingerprint) -> rusqlite::Result<()> {
    db.prepare_cached("INSERT OR REPLACE INTO fingerprints VALUES (?1,?2,?3,?4)")?
        .execute(params![
            path.as_os_str().as_encoded_bytes(),
            stamp,
            f.aspect,
            f.pixels
        ])?;
    Ok(())
}

pub struct Loaded {
    pub fingerprint: Result<Fingerprint, String>,
    pub reused: bool,
    // Present only when a newly decoded fingerprint is safe to persist.
    stamp: Option<Vec<u8>>,
}

pub fn load_batch(
    db: Option<&mut Connection>,
    pool: &rayon::ThreadPool,
    paths: &[PathBuf],
    read: impl Fn(&Path) -> Result<Fingerprint, Box<dyn Error>> + Sync,
    rows: u32,
) -> Vec<Loaded> {
    use rayon::prelude::*;
    let pending: Vec<_> = paths
        .iter()
        .map(|path| {
            let stamp = db.as_ref().and_then(|_| stamp(path));
            let hit = db
                .as_ref()
                .zip(stamp.as_ref())
                .and_then(|(db, stamp)| lookup(db, path, stamp, rows).ok().flatten());
            (path, stamp, hit)
        })
        .collect();
    let loaded: Vec<_> = pool.install(|| {
        pending
            .into_par_iter()
            .map(|(path, before, hit)| match hit {
                Some(f) => Loaded {
                    fingerprint: Ok(f),
                    reused: true,
                    stamp: None,
                },
                None => {
                    let fingerprint = read(path).map_err(|e| e.to_string());
                    let stable = before.filter(|s| stamp(path).as_ref() == Some(s));
                    Loaded {
                        fingerprint,
                        reused: false,
                        stamp: stable,
                    }
                }
            })
            .collect()
    });
    if let Some(db) = db
        && let Err(e) = save_batch(db, paths, &loaded)
    {
        eprintln!("缓存写入失败：{e}");
    }
    loaded
}

fn save_batch(db: &mut Connection, paths: &[PathBuf], loaded: &[Loaded]) -> rusqlite::Result<()> {
    let tx = db.transaction()?;
    for (path, image) in paths.iter().zip(loaded) {
        if let (Some(stamp), Ok(f)) = (&image.stamp, &image.fingerprint) {
            save(&tx, path, stamp, f)?;
        }
    }
    tx.commit()
}

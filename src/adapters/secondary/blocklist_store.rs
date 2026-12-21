//! Blocklist metadata and list-directory storage.
//!
//! Subscriptions live in `$XDG_CONFIG_HOME/informant/blocklists.toml` (mode
//! 0600, parent 0700) and their normalised lists in
//! `$XDG_DATA_HOME/informant/blocklists/<name>/list.txt`. The data directory
//! and each subscription directory are mode 0755 and list files mode 0644 so
//! the root daemon can traverse and read them; nothing in a list is secret.
//! Never writes under `/etc`.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::application::blocklist_manage::{BlocklistCatalog, BlocklistRepository};
use crate::application::blocklist_records::{BlocklistRecord, StoreError, Validators};
use crate::application::blocklist_refresh::{RefreshRead, RefreshWrite};
use crate::domain::blocklist::{
    BlocklistKind, BlocklistSubscription, BlocklistUrl, Refresh, SubscriptionName,
};

/// Largest metadata file that is read.
pub const MAX_METADATA_BYTES: u64 = 1024 * 1024;
const CONFIG_FILE: &str = "blocklists.toml";
const DATA_SUBDIR: &str = "blocklists";

/// Where the store keeps its metadata and lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlocklistPaths {
    /// Metadata file path.
    pub metadata: PathBuf,
    /// Root directory holding one list directory per subscription.
    pub data_dir: PathBuf,
}

/// Default paths from `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `$HOME/.config` and
/// `$HOME/.local/share`.
///
/// `env` looks a variable up; empty and relative values are ignored. `None`
/// when `HOME` and the XDG variable are both unusable.
#[must_use]
pub fn default_paths(env: impl Fn(&str) -> Option<String>) -> Option<BlocklistPaths> {
    let absolute = |name: &str| env(name).filter(|value| Path::new(value).is_absolute());
    let config_base = absolute("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| absolute("HOME").map(|home| Path::new(&home).join(".config")))?;
    let data_base = absolute("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| absolute("HOME").map(|home| Path::new(&home).join(".local/share")))?;
    Some(BlocklistPaths {
        metadata: config_base.join("informant").join(CONFIG_FILE),
        data_dir: data_base.join("informant").join(DATA_SUBDIR),
    })
}

#[derive(Serialize, Deserialize, Default)]
struct FileOut {
    #[serde(default, rename = "blocklist", skip_serializing_if = "Vec::is_empty")]
    entries: Vec<EntryOut>,
}

#[derive(Serialize, Deserialize)]
struct EntryOut {
    name: String,
    url: String,
    kind: String,
    refresh: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_fetched: Option<i64>,
    #[serde(default)]
    entry_count: u32,
    #[serde(default)]
    enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_modified: Option<String>,
}

fn io_err(error: &std::io::Error) -> StoreError {
    StoreError::Io(error.to_string())
}

fn parse_err(error: impl std::fmt::Display) -> StoreError {
    StoreError::Parse(error.to_string())
}

impl TryFrom<EntryOut> for BlocklistRecord {
    type Error = StoreError;

    fn try_from(entry: EntryOut) -> Result<Self, Self::Error> {
        let name: SubscriptionName = entry.name.parse().map_err(parse_err)?;
        let url: BlocklistUrl = entry.url.parse().map_err(parse_err)?;
        let kind: BlocklistKind = entry.kind.parse().map_err(parse_err)?;
        let refresh: Refresh = entry.refresh.parse().map_err(parse_err)?;
        Ok(Self {
            subscription: BlocklistSubscription {
                name,
                url,
                kind,
                refresh,
                last_fetched: entry.last_fetched,
                entry_count: entry.entry_count,
                enabled: entry.enabled,
            },
            validators: Validators {
                etag: entry.etag,
                last_modified: entry.last_modified,
            },
        })
    }
}

impl From<&BlocklistRecord> for EntryOut {
    fn from(record: &BlocklistRecord) -> Self {
        let sub = &record.subscription;
        Self {
            name: sub.name.as_str().to_owned(),
            url: sub.url.as_str().to_owned(),
            kind: sub.kind.as_str().to_owned(),
            refresh: sub.refresh.as_str().to_owned(),
            last_fetched: sub.last_fetched,
            entry_count: sub.entry_count,
            enabled: sub.enabled,
            etag: record.validators.etag.clone(),
            last_modified: record.validators.last_modified.clone(),
        }
    }
}

/// File-backed blocklist metadata store.
#[derive(Debug, Clone)]
pub struct BlocklistStore {
    paths: BlocklistPaths,
}

impl BlocklistStore {
    /// Use `paths` for the metadata and lists.
    ///
    /// # Errors
    /// `ForbiddenPath` when either path is relative, under `/etc`, contains
    /// `..` components or control characters, or the metadata path has no file
    /// name.
    pub fn new(paths: BlocklistPaths) -> Result<Self, StoreError> {
        let bad = |path: &Path| {
            let text = path.to_string_lossy();
            !path.is_absolute()
                || path.starts_with("/etc")
                || path.components().any(|c| c == Component::ParentDir)
                || text.chars().any(char::is_control)
        };
        if bad(&paths.metadata) || paths.metadata.file_name().is_none() || bad(&paths.data_dir) {
            return Err(StoreError::ForbiddenPath(format!(
                "{} or {}",
                paths.metadata.display(),
                paths.data_dir.display()
            )));
        }
        Ok(Self { paths })
    }

    /// The paths this store uses.
    #[must_use]
    pub const fn paths(&self) -> &BlocklistPaths {
        &self.paths
    }

    fn load_all(&self) -> Result<Vec<BlocklistRecord>, StoreError> {
        let file = match File::open(&self.paths.metadata) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(io_err(&error)),
        };
        let mut bytes = Vec::new();
        file.take(MAX_METADATA_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| io_err(&error))?;
        if u64::try_from(bytes.len()).map_or(true, |len| len > MAX_METADATA_BYTES) {
            return Err(StoreError::TooLarge(MAX_METADATA_BYTES));
        }
        let text = String::from_utf8(bytes).map_err(parse_err)?;
        let parsed: FileOut = if text.trim().is_empty() {
            FileOut::default()
        } else {
            toml::from_str(&text).map_err(parse_err)?
        };
        let mut records = Vec::with_capacity(parsed.entries.len());
        for entry in parsed.entries {
            records.push(BlocklistRecord::try_from(entry)?);
        }
        Ok(records)
    }

    fn save_all(&self, records: &[BlocklistRecord]) -> Result<(), StoreError> {
        let dir = self
            .paths
            .metadata
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(|error| io_err(&error))?;
        let file_out = FileOut {
            entries: records.iter().map(EntryOut::from).collect(),
        };
        let text = toml::to_string(&file_out).map_err(parse_err)?;
        let name = self
            .paths
            .metadata
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let tmp = dir.join(format!(".{name}.tmp{}", std::process::id()));
        match fs::remove_file(&tmp) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(io_err(&error)),
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|error| io_err(&error))?;
        let written = file
            .write_all(text.as_bytes())
            .and_then(|()| file.sync_all());
        if let Err(error) = written {
            let _ = fs::remove_file(&tmp);
            return Err(io_err(&error));
        }
        if let Err(error) = fs::rename(&tmp, &self.paths.metadata) {
            let _ = fs::remove_file(&tmp);
            return Err(io_err(&error));
        }
        if let Ok(directory) = File::open(dir) {
            let _ = directory.sync_all();
        }
        Ok(())
    }

    fn ensure_list_dir(&self, name: &SubscriptionName) -> Result<PathBuf, StoreError> {
        // SubscriptionName is a validated slug, so the join cannot escape the
        // data directory; check anyway before creating anything.
        let slug = name.as_str();
        let safe = !slug.is_empty()
            && !slug.starts_with('.')
            && slug
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
        if !safe {
            return Err(StoreError::ForbiddenPath(slug.to_owned()));
        }
        // Create the data dir first, then verify via symlink_metadata that
        // neither it nor the per-subscription directory is a symlink; a
        // symlinked data dir or slug dir could redirect list writes elsewhere.
        DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(&self.paths.data_dir)
            .map_err(|error| io_err(&error))?;
        let data_dir = canonical_dir(&self.paths.data_dir)?;
        let dir = data_dir.join(slug);
        if !dir.starts_with(&data_dir) {
            return Err(StoreError::ForbiddenPath(dir.display().to_string()));
        }
        match DirBuilder::new().mode(0o755).create(&dir) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(io_err(&error)),
        }
        let dir = canonical_dir(&dir)?;
        if !dir.starts_with(&data_dir) {
            return Err(StoreError::ForbiddenPath(dir.display().to_string()));
        }
        // The root daemon reads the lists; make traversal explicit even when
        // the process umask was stricter than 022.
        for path in [&data_dir, &dir] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o755))
                .map_err(|error| io_err(&error))?;
        }
        Ok(dir)
    }

    fn put_record(&self, record: &BlocklistRecord) -> Result<(), StoreError> {
        let mut all = self.load_all()?;
        if let Some(existing) = all
            .iter()
            .find(|r| r.subscription.name == record.subscription.name)
            && existing == record
        {
            return Ok(());
        }
        match all
            .iter_mut()
            .find(|r| r.subscription.name == record.subscription.name)
        {
            Some(slot) => *slot = record.clone(),
            None => all.push(record.clone()),
        }
        self.save_all(&all)
    }
}

/// Canonicalise a directory this store created or found, refusing a symlink
/// or non-directory at the leaf.
fn canonical_dir(path: &Path) -> Result<PathBuf, StoreError> {
    let meta = fs::symlink_metadata(path).map_err(|error| io_err(&error))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(StoreError::ForbiddenPath(path.display().to_string()));
    }
    fs::canonicalize(path).map_err(|error| io_err(&error))
}

impl RefreshRead for BlocklistStore {
    fn get(&self, name: &SubscriptionName) -> Result<Option<BlocklistRecord>, StoreError> {
        Ok(self
            .load_all()?
            .into_iter()
            .find(|record| &record.subscription.name == name))
    }

    fn all(&self) -> Result<Vec<BlocklistRecord>, StoreError> {
        self.load_all()
    }
}

impl RefreshWrite for BlocklistStore {
    fn put(&self, record: &BlocklistRecord) -> Result<(), StoreError> {
        self.put_record(record)
    }

    fn list_dir(&self, name: &SubscriptionName) -> Result<PathBuf, StoreError> {
        self.ensure_list_dir(name)
    }
}

impl BlocklistCatalog for BlocklistStore {
    fn all(&self) -> Result<Vec<BlocklistRecord>, StoreError> {
        self.load_all()
    }
}

impl BlocklistRepository for BlocklistStore {
    fn get(&self, name: &SubscriptionName) -> Result<Option<BlocklistRecord>, StoreError> {
        RefreshRead::get(self, name)
    }

    fn put(&self, record: &BlocklistRecord) -> Result<(), StoreError> {
        self.put_record(record)
    }

    fn list_dir(&self, name: &SubscriptionName) -> Result<PathBuf, StoreError> {
        self.ensure_list_dir(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type R = Result<(), Box<dyn std::error::Error>>;

    fn store_in(dir: &Path) -> Result<BlocklistStore, StoreError> {
        BlocklistStore::new(BlocklistPaths {
            metadata: dir.join("config").join("blocklists.toml"),
            data_dir: dir.join("data").join("blocklists"),
        })
    }

    fn record(enabled: bool) -> Result<BlocklistRecord, Box<dyn std::error::Error>> {
        Ok(BlocklistRecord {
            subscription: BlocklistSubscription {
                name: SubscriptionName::new("My List"),
                url: "https://example.com/list.txt".parse()?,
                kind: BlocklistKind::Hosts,
                refresh: Refresh::Daily,
                last_fetched: Some(123),
                entry_count: 3,
                enabled,
            },
            validators: Validators {
                etag: Some("\"abc\"".into()),
                last_modified: Some("Mon".into()),
            },
        })
    }

    #[test]
    fn round_trip_preserves_every_field() -> R {
        let tmp = tempfile::tempdir()?;
        let store = store_in(tmp.path())?;
        let initial = record(true)?;
        RefreshWrite::put(&store, &initial)?;
        assert_eq!(RefreshRead::all(&store)?, vec![initial.clone()]);
        assert_eq!(
            RefreshRead::get(&store, &initial.subscription.name)?,
            Some(initial.clone())
        );
        let mut disabled = initial;
        disabled.subscription.enabled = false;
        RefreshWrite::put(&store, &disabled)?;
        assert_eq!(BlocklistCatalog::all(&store)?, vec![disabled]);
        let meta = store.paths().metadata.clone();
        assert_eq!(fs::metadata(&meta)?.permissions().mode() & 0o777, 0o600);
        let parent = meta.parent().ok_or("no parent")?;
        assert_eq!(fs::metadata(parent)?.permissions().mode() & 0o777, 0o700);
        Ok(())
    }

    #[test]
    fn missing_metadata_is_empty_list() -> R {
        let tmp = tempfile::tempdir()?;
        let store = store_in(tmp.path())?;
        assert_eq!(RefreshRead::all(&store)?, Vec::new());
        Ok(())
    }

    #[test]
    fn list_directories_are_private_to_the_user_and_readable_by_root() -> R {
        let tmp = tempfile::tempdir()?;
        let store = store_in(tmp.path())?;
        let name = SubscriptionName::new("My List");
        let first = RefreshWrite::list_dir(&store, &name)?;
        let second = RefreshWrite::list_dir(&store, &name)?;
        assert_eq!(first, second);
        assert!(first.starts_with(store.paths().data_dir.as_path()));
        assert_eq!(first.file_name().and_then(|n| n.to_str()), Some("My-List"));
        for path in [&store.paths().data_dir, &first] {
            assert_eq!(fs::metadata(path)?.permissions().mode() & 0o777, 0o755);
        }
        Ok(())
    }

    #[test]
    fn symlinked_list_directory_or_data_dir_is_refused() -> R {
        use std::os::unix::fs::symlink;
        let name = SubscriptionName::new("My List");
        let tmp = tempfile::tempdir()?;
        let store = store_in(tmp.path())?;
        fs::create_dir_all(store.paths().data_dir.clone())?;
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside)?;
        symlink(&outside, store.paths().data_dir.join("My-List"))?;
        assert!(matches!(
            RefreshWrite::list_dir(&store, &name),
            Err(StoreError::ForbiddenPath(_))
        ));
        assert_eq!(fs::read_dir(&outside)?.count(), 0);

        let tmp2 = tempfile::tempdir()?;
        let outside2 = tmp2.path().join("elsewhere");
        fs::create_dir_all(&outside2)?;
        fs::create_dir_all(tmp2.path().join("data"))?;
        symlink(&outside2, tmp2.path().join("data").join("blocklists"))?;
        let store2 = store_in(tmp2.path())?;
        assert!(matches!(
            RefreshWrite::list_dir(&store2, &name),
            Err(StoreError::ForbiddenPath(_))
        ));
        assert_eq!(fs::read_dir(&outside2)?.count(), 0);
        Ok(())
    }

    #[test]
    fn bad_stored_records_are_parse_errors() -> R {
        let tmp = tempfile::tempdir()?;
        let store = store_in(tmp.path())?;
        let meta = store.paths().metadata.clone();
        fs::create_dir_all(meta.parent().ok_or("no parent")?)?;
        fs::write(
            &meta,
            "[[blocklist]]\nname = \"bad name\"\nurl = \"https://example.com/x\"\nkind = \"hosts\"\nrefresh = \"daily\"\n",
        )?;
        assert!(matches!(
            RefreshRead::all(&store),
            Err(StoreError::Parse(_))
        ));
        fs::write(
            &meta,
            "[[blocklist]]\nname = \"Good-Name\"\nurl = \"http://example.com/x\"\nkind = \"hosts\"\nrefresh = \"daily\"\n",
        )?;
        assert!(matches!(
            RefreshRead::all(&store),
            Err(StoreError::Parse(_))
        ));
        Ok(())
    }

    #[test]
    fn forbidden_paths_are_rejected() {
        let paths = |metadata: &str, data_dir: &str| BlocklistPaths {
            metadata: PathBuf::from(metadata),
            data_dir: PathBuf::from(data_dir),
        };
        for (meta, data) in [
            ("/etc/informant/blocklists.toml", "/tmp/x"),
            ("/home/u/../x/blocklists.toml", "/tmp/x"),
            ("rel/blocklists.toml", "/tmp/x"),
            ("/tmp/blocklists.toml", "/etc/x"),
            ("/tmp/blocklists.toml", "/tmp/../x"),
            ("/tmp/blocklists.toml", "relative"),
            ("/tmp/blocklists.toml", "/tmp/a\nb"),
        ] {
            assert!(
                BlocklistStore::new(paths(meta, data)).is_err(),
                "{meta} {data}"
            );
        }
        assert!(BlocklistStore::new(paths("/tmp/blocklists.toml", "/tmp/lists")).is_ok());
    }

    #[test]
    fn default_paths_follow_xdg_and_fall_back_to_home() -> R {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |key: &str| {
                pairs
                    .iter()
                    .find(|(name, _)| *name == key)
                    .map(|(_, value)| (*value).to_owned())
            }
        };
        let got = default_paths(env(&[
            ("XDG_CONFIG_HOME", "/c"),
            ("XDG_DATA_HOME", "/d"),
            ("HOME", "/h"),
        ]))
        .ok_or("no paths");
        if let Ok(paths) = got {
            assert_eq!(
                paths.metadata,
                PathBuf::from("/c/informant/blocklists.toml")
            );
            assert_eq!(paths.data_dir, PathBuf::from("/d/informant/blocklists"));
        } else {
            return Err("expected paths".into());
        }
        let fallback = default_paths(env(&[("HOME", "/h")])).ok_or("no paths");
        if let Ok(paths) = fallback {
            assert_eq!(
                paths.metadata,
                PathBuf::from("/h/.config/informant/blocklists.toml")
            );
            assert_eq!(
                paths.data_dir,
                PathBuf::from("/h/.local/share/informant/blocklists")
            );
        } else {
            return Err("expected fallback paths".into());
        }
        assert!(default_paths(env(&[("XDG_DATA_HOME", "rel")])).is_none());
        Ok(())
    }
}

//! Reading and writing `OpenSnitch` rule files.
//!
//! On disk opensnitchd keeps one rule per file in `/etc/opensnitchd/rules`,
//! in the shape `docs/protocol.md` §7.1 documents: `created` and `updated`
//! are RFC3339 strings and extra fields are ignored. That file shape is not
//! the IPC contract — the socket [`RuleDto`] carries `created` as unix seconds,
//! has no `updated`, and refuses unknown fields — so a file is parsed into
//! [`RuleFileEntry`], which keeps the file form for export, the wire form for
//! `Request::SaveRule`, and the domain [`Rule`] that validates both.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::adapters::primary::cli::rule_time::parse_unix_seconds;
use crate::application::ipc::{OperatorDto, RuleDto};
use crate::domain::rule::Rule;
use crate::domain::value::DomainError;

/// Largest rule file read; real rules are well under a kilobyte.
const MAX_RULE_FILE_BYTES: u64 = 1 << 20;
/// Most files taken from one directory.
const MAX_RULE_FILES: usize = 10_000;

/// Why one rule file was not usable.
#[derive(Debug, Error)]
pub enum RuleFileError {
    /// The file could not be read or written.
    #[error("{0}")]
    Io(#[from] io::Error),
    /// The file is larger than the limit.
    #[error("file is larger than {MAX_RULE_FILE_BYTES} bytes")]
    TooLarge,
    /// The text is not a rule document.
    #[error("not a valid rule file: {0}")]
    Json(#[from] serde_json::Error),
    /// A timestamp field is not RFC3339.
    #[error("{field} is {text:?}, expected an RFC3339 timestamp")]
    BadTimestamp {
        /// Which field held the bad text.
        field: &'static str,
        /// The rejected text.
        text: String,
    },
    /// The rule parsed but a value is not acceptable.
    #[error("rejected: {0}")]
    Invalid(#[from] DomainError),
    /// The destination is a symlink, a non-directory or under /etc.
    #[error("refusing to write a rule at {}", .0.display())]
    ForbiddenPath(PathBuf),
}

/// A directory listing failed.
#[derive(Debug, Error)]
#[error("cannot read {path}: {source}")]
pub struct ListError {
    /// The directory or file.
    pub path: PathBuf,
    /// What went wrong.
    #[source]
    pub source: io::Error,
}

/// A rule file as opensnitchd writes it (`docs/protocol.md` §7.1).
///
/// Unknown fields are ignored on purpose: the daemon may add fields a given
/// Informant build does not know, and that must not make a rule unreadable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleFileDto {
    /// Creation time, RFC3339.
    pub created: String,
    /// Last change time, RFC3339; absent in hand-written files.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub updated: String,
    /// File-name-safe rule name.
    pub name: String,
    /// Free text.
    #[serde(default)]
    pub description: String,
    /// `allow`, `deny` or `reject`.
    pub action: String,
    /// Lifetime.
    pub duration: String,
    /// Condition.
    pub operator: RuleFileOperator,
    /// Evaluated only when true.
    pub enabled: bool,
    /// Wins immediately when it matches.
    #[serde(default)]
    pub precedence: bool,
    /// Suppress match logging.
    #[serde(default)]
    pub nolog: bool,
}

/// An operator in a rule file; unknown fields are ignored like the rule's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleFileOperator {
    /// `simple`, `regexp`, `network`, `lists` or `list`.
    #[serde(rename = "type")]
    pub kind: String,
    /// Operand in the daemon's spelling.
    #[serde(default)]
    pub operand: String,
    /// Literal, pattern, CIDR or list directory.
    #[serde(default)]
    pub data: String,
    /// Case-sensitive comparison.
    #[serde(default)]
    pub sensitive: bool,
    /// Sub-operators of a `list`.
    #[serde(default)]
    pub list: Vec<Self>,
}

impl RuleFileOperator {
    fn to_wire(&self) -> OperatorDto {
        OperatorDto {
            kind: self.kind.clone(),
            operand: self.operand.clone(),
            data: self.data.clone(),
            sensitive: self.sensitive,
            list: self.list.iter().map(Self::to_wire).collect(),
        }
    }
}

impl RuleFileDto {
    /// Convert to the wire shape sent in `Request::SaveRule`: `created` becomes
    /// unix seconds and `updated` is dropped (the socket has no such field).
    ///
    /// # Errors
    /// Fails when `created` or `updated` is not an RFC3339 timestamp.
    pub fn to_wire(&self) -> Result<RuleDto, RuleFileError> {
        let created =
            parse_unix_seconds(&self.created).map_err(|err| RuleFileError::BadTimestamp {
                field: "created",
                text: err.text,
            })?;
        if !self.updated.is_empty() {
            parse_unix_seconds(&self.updated).map_err(|err| RuleFileError::BadTimestamp {
                field: "updated",
                text: err.text,
            })?;
        }
        Ok(RuleDto {
            name: self.name.clone(),
            description: self.description.clone(),
            enabled: self.enabled,
            precedence: self.precedence,
            nolog: self.nolog,
            action: self.action.clone(),
            duration: self.duration.clone(),
            operator: self.operator.to_wire(),
            created,
        })
    }
}

/// One rule file in all three shapes: as read from disk, as sent over IPC,
/// and as a validated domain rule.
#[derive(Debug, Clone)]
pub struct RuleFileEntry {
    /// The file as the daemon writes it; export writes this back.
    pub file: RuleFileDto,
    /// The wire shape for `Request::SaveRule`.
    pub dto: RuleDto,
    /// The validated domain rule.
    pub rule: Rule,
}

/// One rule file and what came of reading it.
#[derive(Debug)]
pub struct RuleFile {
    /// Where it came from.
    pub path: PathBuf,
    /// The validated rule, or why not.
    pub outcome: Result<RuleFileEntry, RuleFileError>,
}

/// Parse and validate one rule document.
///
/// # Errors
/// Fails on bad JSON, a bad timestamp, or a rule the domain refuses.
pub fn parse_rule(bytes: &[u8]) -> Result<RuleFileEntry, RuleFileError> {
    let file: RuleFileDto = serde_json::from_slice(bytes)?;
    let dto = file.to_wire()?;
    let rule = Rule::try_from(&dto)?;
    Ok(RuleFileEntry { file, dto, rule })
}

fn read_rule_file(path: &Path) -> Result<RuleFileEntry, RuleFileError> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_RULE_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_RULE_FILE_BYTES {
        return Err(RuleFileError::TooLarge);
    }
    parse_rule(&bytes)
}

fn is_json(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "json")
}

/// Read a rule file, or every `*.json` file of a directory in name order.
///
/// # Errors
/// Fails when `path` does not exist or the directory cannot be listed;
/// individual bad files are reported in the result instead.
pub fn read_rules(path: &Path) -> Result<Vec<RuleFile>, ListError> {
    let wrap = |source| ListError {
        path: path.to_owned(),
        source,
    };
    let meta = fs::metadata(path).map_err(wrap)?;
    let mut paths = if meta.is_dir() {
        let mut found = Vec::new();
        for entry in fs::read_dir(path).map_err(wrap)? {
            let entry = entry.map_err(wrap)?;
            let file = entry.path();
            if is_json(&file) && entry.file_type().is_ok_and(|t| t.is_file()) {
                found.push(file);
            }
            if found.len() >= MAX_RULE_FILES {
                break;
            }
        }
        found
    } else {
        vec![path.to_owned()]
    };
    paths.sort();
    Ok(paths
        .into_iter()
        .map(|file| RuleFile {
            outcome: read_rule_file(&file),
            path: file,
        })
        .collect())
}

/// Refuse a path that exists as a symlink; missing paths are fine.
fn refuse_symlink(path: &Path) -> Result<(), RuleFileError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Err(RuleFileError::ForbiddenPath(path.to_owned()))
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(RuleFileError::Io(error)),
    }
}

/// Write `entry` in the daemon's file shape as `<dir>/<name>.json`, replacing
/// an older copy. The name is a validated `RuleName`, so it is safe as a file
/// name.
///
/// The directory is canonicalised and refused when it is under /etc; a
/// symlink planted at the staging or target name is refused instead of
/// followed. The staging file is opened with `create_new` (`O_CREAT|O_EXCL`),
/// so even a symlink that appears after the check cannot redirect the write.
///
/// # Errors
/// Fails on I/O or serialisation errors, and with
/// [`RuleFileError::ForbiddenPath`] for a symlinked destination.
pub fn write_rule(dir: &Path, entry: &RuleFileEntry) -> Result<PathBuf, RuleFileError> {
    let name = entry.rule.name.as_str();
    let canonical_dir = fs::canonicalize(dir)?;
    if !fs::symlink_metadata(&canonical_dir)?.is_dir() || canonical_dir.starts_with("/etc") {
        return Err(RuleFileError::ForbiddenPath(dir.to_owned()));
    }
    let target = canonical_dir.join(format!("{name}.json"));
    let staging = canonical_dir.join(format!(".{name}.json.tmp"));
    refuse_symlink(&target)?;
    match fs::symlink_metadata(&staging) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
            return Err(RuleFileError::ForbiddenPath(staging));
        }
        Ok(_) => fs::remove_file(&staging)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(RuleFileError::Io(error)),
    }
    let mut text = serde_json::to_vec_pretty(&entry.file)?;
    text.push(b'\n');
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(&staging)
        .map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                RuleFileError::ForbiddenPath(staging.clone())
            } else {
                RuleFileError::Io(error)
            }
        })?;
    let written = (|| -> Result<(), RuleFileError> {
        file.write_all(&text)?;
        file.sync_all()?;
        fs::rename(&staging, &target)?;
        Ok(())
    })();
    if written.is_err() {
        let _ = fs::remove_file(&staging);
    }
    written?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    type R = Result<(), Box<dyn std::error::Error>>;

    /// Real daemon shape: RFC3339 timestamps and an `updated` field.
    const DAEMON: &str = include_str!("../../../../tests/fixtures/rule_files/process_any.json");
    /// Wire shape: integer `created`, no `updated`. This is a `RuleDto` fixture.
    const WIRE: &str = include_str!("../../../../tests/fixtures/rules/process_any.json");

    #[test]
    fn parses_a_daemon_shaped_file() -> R {
        let entry = parse_rule(DAEMON.as_bytes())?;
        assert_eq!(entry.file.name, "allow-12h-simple-usr-bin-firefox");
        assert!(entry.file.updated.ends_with('Z'));
        assert_eq!(entry.dto.created, 1_700_000_000);
        assert_eq!(entry.rule.created, 1_700_000_000);
        assert_eq!(entry.rule.name.as_str(), entry.dto.name);
        Ok(())
    }

    #[test]
    fn accepts_fractional_offsets_and_unknown_fields() -> R {
        let text = DAEMON.replace(
            r#""created": "2023-11-14T22:13:20Z""#,
            r#""created": "2023-11-14T23:13:20.123456789+01:00", "comment": "kept by the daemon""#,
        );
        assert_ne!(text, DAEMON);
        let entry = parse_rule(text.as_bytes())?;
        assert_eq!(entry.dto.created, 1_700_000_000);
        // Unknown fields inside the operator are ignored too.
        let nested = text.replace(
            r#""sensitive": false,"#,
            r#""sensitive": false, "extra": 1,"#,
        );
        assert!(parse_rule(nested.as_bytes()).is_ok());
        Ok(())
    }

    #[test]
    fn wire_shaped_fixture_is_a_rule_dto_not_a_rule_file() -> R {
        // The socket contract still accepts its own fixtures...
        let dto: RuleDto = serde_json::from_str(WIRE)?;
        assert_eq!(dto.created, 1_700_000_000);
        // ...but an integer `created` is not what the daemon writes on disk.
        assert!(matches!(
            parse_rule(WIRE.as_bytes()),
            Err(RuleFileError::Json(_))
        ));
        Ok(())
    }

    #[test]
    fn rejects_bad_json_bad_timestamps_and_bad_operators() {
        assert!(matches!(parse_rule(b"{nope"), Err(RuleFileError::Json(_))));
        let bad_time = DAEMON.replace(
            r#""created": "2023-11-14T22:13:20Z""#,
            r#""created": "yesterday""#,
        );
        assert!(matches!(
            parse_rule(bad_time.as_bytes()),
            Err(RuleFileError::BadTimestamp {
                field: "created",
                ..
            })
        ));
        let bad_updated = DAEMON.replace(
            r#""updated": "2023-11-14T22:13:20.209804547Z""#,
            r#""updated": "2023-11-14""#,
        );
        assert!(matches!(
            parse_rule(bad_updated.as_bytes()),
            Err(RuleFileError::BadTimestamp {
                field: "updated",
                ..
            })
        ));
        let bad = DAEMON.replace("process.path", "no.such.operand");
        assert!(matches!(
            parse_rule(bad.as_bytes()),
            Err(RuleFileError::Invalid(_))
        ));
        let nil = DAEMON.replace(r#""data":"/usr/bin/firefox""#, r#""data":"""#);
        assert_ne!(nil, DAEMON);
        assert!(parse_rule(nil.as_bytes()).is_err());
    }

    #[test]
    fn write_then_read_is_identity() -> R {
        let tmp = tempfile::tempdir()?;
        let entry = parse_rule(DAEMON.as_bytes())?;
        write_rule(tmp.path(), &entry)?;
        let files = read_rules(tmp.path())?;
        assert_eq!(files.len(), 1);
        let back = files.into_iter().next().ok_or("empty")?.outcome?;
        assert_eq!(back.file, entry.file);
        assert_eq!(back.dto, entry.dto);
        assert_eq!(back.rule, entry.rule);
        Ok(())
    }

    #[test]
    fn missing_path_is_a_list_error() {
        assert!(read_rules(Path::new("/nonexistent/rules")).is_err());
    }

    #[test]
    fn write_rule_refuses_a_planted_staging_symlink() -> R {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir()?;
        let outside = tmp.path().join("outside.txt");
        fs::write(&outside, "untouched\n")?;
        let entry = parse_rule(DAEMON.as_bytes())?;
        let staging = tmp
            .path()
            .join(format!(".{}.json.tmp", entry.rule.name.as_str()));
        symlink(&outside, &staging)?;
        let result = write_rule(tmp.path(), &entry);
        assert!(
            matches!(result, Err(RuleFileError::ForbiddenPath(_))),
            "{result:?}"
        );
        assert_eq!(fs::read_to_string(&outside)?, "untouched\n");
        assert!(fs::symlink_metadata(&staging)?.file_type().is_symlink());
        Ok(())
    }

    #[test]
    fn write_rule_refuses_a_symlinked_target() -> R {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir()?;
        let outside = tmp.path().join("outside.txt");
        fs::write(&outside, "untouched\n")?;
        let entry = parse_rule(DAEMON.as_bytes())?;
        let target = tmp
            .path()
            .join(format!("{}.json", entry.rule.name.as_str()));
        symlink(&outside, &target)?;
        let result = write_rule(tmp.path(), &entry);
        assert!(
            matches!(result, Err(RuleFileError::ForbiddenPath(_))),
            "{result:?}"
        );
        assert_eq!(fs::read_to_string(&outside)?, "untouched\n");
        Ok(())
    }

    #[test]
    fn write_rule_refuses_etc_and_replaces_a_stale_staging_file() -> R {
        let entry = parse_rule(DAEMON.as_bytes())?;
        assert!(matches!(
            write_rule(Path::new("/etc"), &entry),
            Err(RuleFileError::ForbiddenPath(_))
        ));
        let tmp = tempfile::tempdir()?;
        let stale = tmp
            .path()
            .join(format!(".{}.json.tmp", entry.rule.name.as_str()));
        fs::write(&stale, "stale")?;
        write_rule(tmp.path(), &entry)?;
        let mut names = Vec::new();
        for entry in fs::read_dir(tmp.path())? {
            names.push(entry?.file_name().to_string_lossy().into_owned());
        }
        assert_eq!(names, vec![format!("{}.json", entry.rule.name.as_str())]);
        Ok(())
    }
}

//! Reading and writing opensnitch rule JSON files.
//!
//! A file is parsed into a [`RuleDto`] (the shape the agent's socket takes)
//! and then validated by converting it to a domain [`Rule`], the same
//! conversion the agent runs, so a bad operator is reported per file before
//! anything is sent.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::application::ipc::RuleDto;
use crate::domain::rule::Rule;
use crate::domain::value::DomainError;

/// The daemon's rule directory. Only ever read.
pub const DEFAULT_RULES_DIR: &str = "/etc/opensnitchd/rules";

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
    /// The rule parsed but a value is not acceptable.
    #[error("rejected: {0}")]
    Invalid(#[from] DomainError),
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

/// One rule file and what came of reading it.
#[derive(Debug)]
pub struct RuleFile {
    /// Where it came from.
    pub path: PathBuf,
    /// The validated rule (DTO for sending, domain value for display), or why not.
    pub outcome: Result<(RuleDto, Rule), RuleFileError>,
}

/// Parse and validate one rule document.
///
/// # Errors
/// Fails on bad JSON or a rule the domain refuses.
pub fn parse_rule(bytes: &[u8]) -> Result<(RuleDto, Rule), RuleFileError> {
    let dto: RuleDto = serde_json::from_slice(bytes)?;
    let rule = Rule::try_from(&dto)?;
    Ok((dto, rule))
}

fn read_rule_file(path: &Path) -> Result<(RuleDto, Rule), RuleFileError> {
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

/// Write `dto` as `<dir>/<name>.json`, replacing an older copy. The name is
/// a validated `RuleName`, so it is safe as a file name.
///
/// # Errors
/// Fails on I/O or serialisation errors.
pub fn write_rule(dir: &Path, dto: &RuleDto) -> Result<PathBuf, RuleFileError> {
    let target = dir.join(format!("{}.json", dto.name));
    let staging = dir.join(format!(".{}.json.tmp", dto.name));
    let mut text = serde_json::to_vec_pretty(dto)?;
    text.push(b'\n');
    let mut file = File::create(&staging)?;
    file.write_all(&text)?;
    file.sync_all()?;
    fs::rename(&staging, &target)?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    type R = Result<(), Box<dyn std::error::Error>>;

    const GOOD: &str = r#"{"created":1,"name":"a","action":"allow","duration":"always","enabled":true,
        "operator":{"type":"simple","operand":"process.path","data":"/usr/bin/x"}}"#;

    #[test]
    fn parses_a_minimal_rule() -> R {
        let (dto, rule) = parse_rule(GOOD.as_bytes())?;
        assert_eq!(dto.name, "a");
        assert_eq!(rule.name.as_str(), "a");
        Ok(())
    }

    #[test]
    fn rejects_bad_json_and_bad_operators() {
        assert!(matches!(parse_rule(b"{nope"), Err(RuleFileError::Json(_))));
        let bad = GOOD.replace("process.path", "no.such.operand");
        assert!(matches!(
            parse_rule(bad.as_bytes()),
            Err(RuleFileError::Invalid(_))
        ));
        let nil = GOOD.replace(r#""data":"/usr/bin/x""#, r#""data":"""#);
        assert!(parse_rule(nil.as_bytes()).is_err());
    }

    #[test]
    fn write_then_read_is_identity() -> R {
        let tmp = tempfile::tempdir()?;
        let (dto, _) = parse_rule(GOOD.as_bytes())?;
        write_rule(tmp.path(), &dto)?;
        let files = read_rules(tmp.path())?;
        assert_eq!(files.len(), 1);
        let (back, _) = files.into_iter().next().ok_or("empty")?.outcome?;
        assert_eq!(back, dto);
        Ok(())
    }

    #[test]
    fn missing_path_is_a_list_error() {
        assert!(read_rules(Path::new("/nonexistent/rules")).is_err());
    }
}

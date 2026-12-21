//! Local MaxMind-format country database adapter.
//!
//! The database path comes from `[geoip] database` in the user's
//! `config.toml` (`GeoLite2-Country.mmdb` or a DB-IP country lite file). The
//! adapter never fetches anything over the network. With the `geoip` feature
//! off, or the file missing or outside the allowed directories, it reports
//! [`CountryUnavailable`] so the monitor can disable Country grouping and the
//! `country:` token with an explanation.

use crate::application::country_lookup::{CountryDatabase, CountryUnavailable};

#[cfg(feature = "geoip")]
use std::net::IpAddr;
#[cfg(feature = "geoip")]
use std::path::{Component, Path, PathBuf};

#[cfg(feature = "geoip")]
use maxminddb::{Reader, geoip2};

/// Largest database file that will be read into memory.
#[cfg(feature = "geoip")]
const MAX_DATABASE_BYTES: u64 = 64 * 1024 * 1024;

/// Standard read-only locations where distribution packages put `GeoIP` files.
#[cfg(feature = "geoip")]
const SYSTEM_DATABASE_DIRS: [&str; 2] = ["/usr/share/GeoIP", "/var/lib/GeoIP"];

/// Open the country database configured in the user's settings file.
///
/// Reads `[geoip] database` from `$XDG_CONFIG_HOME/informant/config.toml`
/// (relative paths resolve against the informant config directory). The file
/// must canonicalise inside the informant config/data directories or
/// `/usr/share/GeoIP` / `/var/lib/GeoIP`.
///
/// # Errors
///
/// Returns [`CountryUnavailable`] when the `geoip` feature is off, no database
/// is configured, the configured path escapes the allowed directories, or the
/// file cannot be opened as a `MaxMind` database.
pub fn open_configured(
    env: impl Fn(&str) -> Option<String>,
) -> Result<Box<dyn CountryDatabase>, CountryUnavailable> {
    #[cfg(not(feature = "geoip"))]
    {
        let _ = env;
        Err(CountryUnavailable::FeatureDisabled)
    }
    #[cfg(feature = "geoip")]
    {
        open_feature(env)
    }
}

#[cfg(feature = "geoip")]
fn open_feature(
    env: impl Fn(&str) -> Option<String>,
) -> Result<Box<dyn CountryDatabase>, CountryUnavailable> {
    use crate::adapters::secondary::config_file::{self, ConfigFile};

    let config_path = config_file::default_path(&env).ok_or(CountryUnavailable::NotConfigured)?;
    let config = ConfigFile::new(config_path)
        .map_err(|error| CountryUnavailable::Path(format!("config.toml: {error}")))?;
    let configured = config
        .geoip_database()
        .map_err(|error| CountryUnavailable::Path(format!("config.toml: {error}")))?
        .ok_or(CountryUnavailable::NotConfigured)?;
    let roots = allowed_roots(&env);
    open_database(&configured, &roots)
}

/// Directories a configured database may resolve inside: the informant config
/// and data directories (the config directory first, so relative paths resolve
/// there) plus the distribution `GeoIP` directories.
#[cfg(feature = "geoip")]
fn allowed_roots(env: &impl Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let absolute = |name: &str| {
        env(name)
            .filter(|value| Path::new(value).is_absolute())
            .map(PathBuf::from)
    };
    let mut roots = Vec::new();
    let config_base =
        absolute("XDG_CONFIG_HOME").or_else(|| absolute("HOME").map(|home| home.join(".config")));
    if let Some(base) = config_base {
        roots.push(base.join("informant"));
    }
    let data_base = absolute("XDG_DATA_HOME")
        .or_else(|| absolute("HOME").map(|home| home.join(".local/share")));
    if let Some(base) = data_base {
        roots.push(base.join("informant"));
    }
    for dir in SYSTEM_DATABASE_DIRS {
        roots.push(PathBuf::from(dir));
    }
    roots
}

#[cfg(feature = "geoip")]
fn open_database(
    configured: &Path,
    allowed_roots: &[PathBuf],
) -> Result<Box<dyn CountryDatabase>, CountryUnavailable> {
    let canonical = canonical_database(configured, allowed_roots)?;
    let bytes = read_database_file(&canonical, configured, MAX_DATABASE_BYTES)?;
    let reader = Reader::from_source(bytes)
        .map_err(|error| CountryUnavailable::Database(error.to_string()))?;
    Ok(Box::new(GeoIpDatabase { reader }))
}

/// Read the database with a hard cap on the bytes actually read. Opening the
/// file once and wrapping it in `take` avoids the metadata-then-read race: a
/// file that grows or is swapped after a check still cannot make the adapter
/// allocate more than `max_bytes + 1`.
#[cfg(feature = "geoip")]
fn read_database_file(
    canonical: &Path,
    configured: &Path,
    max_bytes: u64,
) -> Result<Vec<u8>, CountryUnavailable> {
    use std::io::Read;

    let path_error = |error: std::io::Error| {
        CountryUnavailable::Path(format!("{}: {error}", configured.display()))
    };
    let file = std::fs::File::open(canonical).map_err(path_error)?;
    if !file.metadata().map_err(path_error)?.is_file() {
        return Err(CountryUnavailable::Path(format!(
            "{}: not a regular file",
            configured.display()
        )));
    }
    let mut bytes = Vec::new();
    let mut limited = file.take(max_bytes.saturating_add(1));
    limited.read_to_end(&mut bytes).map_err(path_error)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > max_bytes {
        return Err(CountryUnavailable::Path(format!(
            "{}: larger than {max_bytes} bytes",
            configured.display()
        )));
    }
    Ok(bytes)
}

#[cfg(feature = "geoip")]
fn canonical_database(
    configured: &Path,
    allowed_roots: &[PathBuf],
) -> Result<PathBuf, CountryUnavailable> {
    if configured.as_os_str().is_empty() {
        return Err(CountryUnavailable::Path(
            "database path is empty".to_owned(),
        ));
    }
    if configured.components().any(|c| c == Component::ParentDir) {
        return Err(CountryUnavailable::Path(format!(
            "{}: path must not contain '..'",
            configured.display()
        )));
    }
    let candidate = if configured.is_absolute() {
        configured.to_path_buf()
    } else {
        let base = allowed_roots.first().ok_or_else(|| {
            CountryUnavailable::Path("no allowed directory for a relative database path".to_owned())
        })?;
        base.join(configured)
    };
    let canonical = candidate
        .canonicalize()
        .map_err(|error| CountryUnavailable::Path(format!("{}: {error}", configured.display())))?;
    let allowed = allowed_roots.iter().any(|root| {
        root.canonicalize()
            .is_ok_and(|root| canonical.starts_with(&root))
    });
    if !allowed {
        return Err(CountryUnavailable::Path(format!(
            "{}: outside the allowed GeoIP directories",
            configured.display()
        )));
    }
    Ok(canonical)
}

#[cfg(feature = "geoip")]
#[derive(Debug)]
struct GeoIpDatabase {
    reader: Reader<Vec<u8>>,
}

#[cfg(feature = "geoip")]
impl CountryDatabase for GeoIpDatabase {
    fn lookup_country(&self, ip: IpAddr) -> Option<[u8; 2]> {
        let result = self.reader.lookup(ip).ok()?;
        let record = result.decode::<geoip2::Country<'_>>().ok()??;
        let code = record
            .country
            .iso_code
            .or(record.registered_country.iso_code)?;
        iso_code_bytes(code)
    }
}

#[cfg(feature = "geoip")]
const fn iso_code_bytes(code: &str) -> Option<[u8; 2]> {
    match code.as_bytes() {
        [a, b] if a.is_ascii_alphabetic() && b.is_ascii_alphabetic() => {
            Some([a.to_ascii_uppercase(), b.to_ascii_uppercase()])
        }
        _ => None,
    }
}

#[cfg(all(test, feature = "geoip"))]
mod tests {
    use std::collections::HashMap;
    use std::fs;

    use super::*;

    type R = Result<(), Box<dyn std::error::Error>>;

    fn env_map(vars: &[(&str, String)]) -> HashMap<String, String> {
        vars.iter()
            .map(|(key, value)| ((*key).to_owned(), value.clone()))
            .collect()
    }

    fn paths(tmp: &tempfile::TempDir) -> R2 {
        let config = tmp.path().join("config");
        let data = tmp.path().join("data");
        fs::create_dir_all(config.join("informant"))?;
        fs::create_dir_all(data.join("informant"))?;
        Ok(env_map(&[
            ("XDG_CONFIG_HOME", config.to_string_lossy().into_owned()),
            ("XDG_DATA_HOME", data.to_string_lossy().into_owned()),
        ]))
    }

    type R2 = Result<HashMap<String, String>, Box<dyn std::error::Error>>;

    fn write_config(tmp: &tempfile::TempDir, body: &str) -> R {
        let dir = tmp.path().join("config").join("informant");
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("config.toml"), body)?;
        Ok(())
    }

    #[test]
    fn unconfigured_database_reports_not_configured() -> R {
        let tmp = tempfile::tempdir()?;
        let vars = paths(&tmp)?;
        let error = open_configured(|key| vars.get(key).cloned())
            .err()
            .ok_or("expected an error")?;
        assert!(
            matches!(error, CountryUnavailable::NotConfigured),
            "{error:?}"
        );
        Ok(())
    }

    #[test]
    fn missing_database_file_reports_its_path() -> R {
        let tmp = tempfile::tempdir()?;
        let vars = paths(&tmp)?;
        write_config(&tmp, "[geoip]\ndatabase = \"geo.mmdb\"\n")?;
        let error = open_configured(|key| vars.get(key).cloned())
            .err()
            .ok_or("expected an error")?;
        match error {
            CountryUnavailable::Path(reason) => {
                assert!(reason.contains("geo.mmdb"), "{reason}");
            }
            other => return Err(format!("expected a path error, got {other:?}").into()),
        }
        Ok(())
    }

    #[test]
    fn parent_directory_traversal_is_refused() -> R {
        let tmp = tempfile::tempdir()?;
        let vars = paths(&tmp)?;
        fs::write(tmp.path().join("config").join("escape.mmdb"), "garbage")?;
        write_config(&tmp, "[geoip]\ndatabase = \"../escape.mmdb\"\n")?;
        let error = open_configured(|key| vars.get(key).cloned())
            .err()
            .ok_or("expected an error")?;
        match error {
            CountryUnavailable::Path(reason) => {
                assert!(reason.contains(".."), "{reason}");
            }
            other => return Err(format!("expected a path error, got {other:?}").into()),
        }
        Ok(())
    }

    #[test]
    fn absolute_path_outside_allowed_directories_is_refused() -> R {
        let tmp = tempfile::tempdir()?;
        let vars = paths(&tmp)?;
        let outside = tmp.path().join("outside.mmdb");
        fs::write(&outside, "garbage")?;
        write_config(
            &tmp,
            &format!("[geoip]\ndatabase = {:?}\n", outside.to_string_lossy()),
        )?;
        let error = open_configured(|key| vars.get(key).cloned())
            .err()
            .ok_or("expected an error")?;
        match error {
            CountryUnavailable::Path(reason) => {
                assert!(reason.contains("outside"), "{reason}");
            }
            other => return Err(format!("expected a path error, got {other:?}").into()),
        }
        Ok(())
    }

    #[test]
    fn symlink_escaping_the_allowed_directory_is_refused() -> R {
        let tmp = tempfile::tempdir()?;
        let vars = paths(&tmp)?;
        let outside = tmp.path().join("outside.mmdb");
        fs::write(&outside, "garbage")?;
        let link = tmp.path().join("config").join("informant").join("geo.mmdb");
        std::os::unix::fs::symlink(&outside, &link)?;
        write_config(&tmp, "[geoip]\ndatabase = \"geo.mmdb\"\n")?;
        let error = open_configured(|key| vars.get(key).cloned())
            .err()
            .ok_or("expected an error")?;
        match error {
            CountryUnavailable::Path(reason) => {
                assert!(reason.contains("outside"), "{reason}");
            }
            other => return Err(format!("expected a path error, got {other:?}").into()),
        }
        Ok(())
    }

    #[test]
    fn relative_path_inside_the_config_directory_is_opened_and_validated() -> R {
        let tmp = tempfile::tempdir()?;
        let vars = paths(&tmp)?;
        let db = tmp.path().join("config").join("informant").join("geo.mmdb");
        fs::write(&db, "not a maxmind database")?;
        write_config(&tmp, "[geoip]\ndatabase = \"geo.mmdb\"\n")?;
        let error = open_configured(|key| vars.get(key).cloned())
            .err()
            .ok_or("expected an error")?;
        assert!(
            matches!(error, CountryUnavailable::Database(_)),
            "expected the reader to reject the file, got {error:?}"
        );
        Ok(())
    }

    #[test]
    fn oversized_database_is_refused_by_the_bounded_read() -> R {
        let tmp = tempfile::tempdir()?;
        let db = tmp.path().join("big.mmdb");
        fs::write(&db, "0123456789")?;
        let canonical = fs::canonicalize(&db)?;
        let error = read_database_file(&canonical, Path::new("big.mmdb"), 8)
            .err()
            .ok_or("expected an error")?;
        match error {
            CountryUnavailable::Path(reason) => {
                assert!(reason.contains("larger than 8 bytes"), "{reason}");
            }
            other => return Err(format!("expected a path error, got {other:?}").into()),
        }
        // A file at the cap is read whole.
        let bytes = read_database_file(&canonical, Path::new("big.mmdb"), 10)
            .map_err(|error| error.to_string())?;
        assert_eq!(bytes, b"0123456789");
        Ok(())
    }

    #[test]
    fn non_regular_database_is_refused() -> R {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("dir.mmdb");
        fs::create_dir(&dir)?;
        let error = read_database_file(&dir, Path::new("dir.mmdb"), 64)
            .err()
            .ok_or("expected an error")?;
        match error {
            CountryUnavailable::Path(reason) => {
                assert!(reason.contains("not a regular file"), "{reason}");
            }
            other => return Err(format!("expected a path error, got {other:?}").into()),
        }
        Ok(())
    }

    #[test]
    fn iso_code_bytes_accepts_only_two_letters() {
        assert_eq!(iso_code_bytes("DE"), Some(*b"DE"));
        assert_eq!(iso_code_bytes("de"), Some(*b"DE"));
        assert_eq!(iso_code_bytes("usa"), None);
        assert_eq!(iso_code_bytes("D"), None);
        assert_eq!(iso_code_bytes(""), None);
        assert_eq!(iso_code_bytes("D1"), None);
        assert_eq!(iso_code_bytes("d\u{00e9}"), None);
    }
}

#[cfg(all(test, not(feature = "geoip")))]
mod disabled_tests {
    use super::*;

    #[test]
    fn without_the_feature_lookup_is_disabled() -> Result<(), String> {
        match open_configured(|_| None) {
            Err(CountryUnavailable::FeatureDisabled) => Ok(()),
            Err(other) => Err(format!("expected FeatureDisabled, got {other:?}")),
            Ok(_) => Err("expected lookup to be disabled".to_owned()),
        }
    }
}

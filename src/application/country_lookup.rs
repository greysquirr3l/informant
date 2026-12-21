//! Destination country lookup for grouping and the `country:` search token.
//!
//! Pure application policy around one narrow port: private, loopback and
//! link-local addresses resolve to [`Country::Local`] without consulting the
//! database, and database answers are cached in a bounded LRU whose
//! least-recently-used entry is evicted when an insert would exceed
//! [`CACHE_CAPACITY`]. The port never fetches anything over the network.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::net::IpAddr;

use crate::domain::search::{Query, Term, is_local_network};

/// Maximum number of addresses kept in the lookup cache.
pub const CACHE_CAPACITY: usize = 4096;

/// A destination location resolved for grouping and search.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Country {
    /// Private, loopback or link-local destination; never sent to the database.
    Local,
    /// Upper-case ISO 3166-1 alpha-2 country code.
    Code([u8; 2]),
}

/// Why country grouping and the `country:` token are disabled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CountryUnavailable {
    /// Built without the `geoip` feature.
    FeatureDisabled,
    /// The settings file names no database.
    NotConfigured,
    /// The database path is unusable (missing, outside allowed directories, ...).
    Path(String),
    /// The file is not a readable MaxMind-format database.
    Database(String),
}

impl CountryUnavailable {
    /// The explanation shown on the disabled Country control and as the note
    /// when a `country:` search is refused.
    #[must_use]
    pub fn explanation(&self) -> String {
        match self {
            Self::FeatureDisabled => "Country grouping needs the geoip feature".to_owned(),
            Self::NotConfigured => {
                "Country grouping needs a GeoIP database; set [geoip] database in config.toml"
                    .to_owned()
            }
            Self::Path(reason) => format!("Country grouping needs a GeoIP database: {reason}"),
            Self::Database(reason) => {
                format!("Country grouping needs a valid GeoIP database: {reason}")
            }
        }
    }
}

impl fmt::Display for CountryUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.explanation())
    }
}

/// Whether country lookup is usable by the monitor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CountryAvailability {
    /// A database is loaded and lookups are enabled.
    Available,
    /// Disabled; the reason carries the user-facing explanation.
    Disabled(CountryUnavailable),
}

impl CountryAvailability {
    /// Whether lookups and the Country group-by are enabled.
    #[must_use]
    pub const fn is_available(&self) -> bool {
        matches!(self, Self::Available)
    }

    /// The explanation when disabled, or `None` when available.
    #[must_use]
    pub fn explanation(&self) -> Option<String> {
        match self {
            Self::Available => None,
            Self::Disabled(reason) => Some(reason.explanation()),
        }
    }
}

/// Narrow port: a local MaxMind-format database adapter.
///
/// Implementations must answer only from local files and must never make
/// network requests.
pub trait CountryDatabase {
    /// Upper-case ISO 3166-1 alpha-2 code for `ip`, or `None` when the database
    /// has no record for it.
    fn lookup_country(&self, ip: IpAddr) -> Option<[u8; 2]>;
}

impl<D: CountryDatabase + ?Sized> CountryDatabase for Box<D> {
    fn lookup_country(&self, ip: IpAddr) -> Option<[u8; 2]> {
        (**self).lookup_country(ip)
    }
}

/// A lookup whose database is chosen at run time (present or not).
pub type DynCountryLookup = CountryLookup<Box<dyn CountryDatabase>>;

/// One cache probe: absent, or the stored answer (which may be `None` when
/// the database had no record for the address).
#[derive(Debug, Clone, Copy)]
enum Cached {
    Absent,
    Answer(Option<[u8; 2]>),
}

/// Bounded least-recently-used cache of database answers.
#[derive(Debug)]
struct Lru {
    entries: HashMap<IpAddr, (Option<[u8; 2]>, u64)>,
    order: BTreeMap<u64, IpAddr>,
    next_stamp: u64,
}

impl Lru {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            order: BTreeMap::new(),
            next_stamp: 0,
        }
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    fn stamp(&mut self) -> u64 {
        if self.next_stamp == u64::MAX {
            // Practically unreachable; reset so eviction still bounds the map.
            self.entries.clear();
            self.order.clear();
            self.next_stamp = 0;
        }
        self.next_stamp = self.next_stamp.saturating_add(1);
        self.next_stamp
    }

    fn get(&mut self, ip: IpAddr) -> Cached {
        let Some((value, old_stamp)) = self.entries.get(&ip).copied() else {
            return Cached::Absent;
        };
        self.order.remove(&old_stamp);
        let stamp = self.stamp();
        self.entries.insert(ip, (value, stamp));
        self.order.insert(stamp, ip);
        Cached::Answer(value)
    }

    fn insert(&mut self, ip: IpAddr, value: Option<[u8; 2]>) {
        if let Some((_, old_stamp)) = self.entries.get(&ip).copied() {
            self.order.remove(&old_stamp);
        } else if self.entries.len() >= CACHE_CAPACITY
            && let Some((_, evicted)) = self.order.pop_first()
        {
            self.entries.remove(&evicted);
        }
        let stamp = self.stamp();
        self.entries.insert(ip, (value, stamp));
        self.order.insert(stamp, ip);
    }
}

/// Lookup handler: local-range fast path, then the bounded LRU, then the port.
pub struct CountryLookup<D: CountryDatabase> {
    database: D,
    cache: Lru,
}

impl<D: CountryDatabase> fmt::Debug for CountryLookup<D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CountryLookup")
            .field("cached", &self.cache.len())
            .finish_non_exhaustive()
    }
}

impl<D: CountryDatabase> CountryLookup<D> {
    /// Wrap `database`; the cache starts empty.
    #[must_use]
    pub fn new(database: D) -> Self {
        Self {
            database,
            cache: Lru::new(),
        }
    }

    /// Resolve `ip`.
    ///
    /// Local ranges resolve to [`Country::Local`] without calling the database
    /// and without entering the cache. Other addresses reuse a cached answer or
    /// consult the database once; the least-recently-used entry is evicted when
    /// a new address would exceed [`CACHE_CAPACITY`].
    #[must_use]
    pub fn resolve(&mut self, ip: IpAddr) -> Option<Country> {
        if is_local_network(ip) {
            return Some(Country::Local);
        }
        match self.cache.get(ip) {
            Cached::Answer(cached) => return cached.map(Country::Code),
            Cached::Absent => {}
        }
        let answer = self.database.lookup_country(ip);
        self.cache.insert(ip, answer);
        answer.map(Country::Code)
    }

    /// Number of cached addresses, bounded by [`CACHE_CAPACITY`].
    #[cfg(test)]
    #[must_use]
    pub(crate) fn cached_len(&self) -> usize {
        self.cache.len()
    }
}

/// Why `query` cannot run: it uses a `country:` token while lookup is off.
///
/// Returns `None` when lookup is available or the query has no country term.
#[must_use]
pub fn country_query_disabled(query: &Query, availability: &CountryAvailability) -> Option<String> {
    if availability.is_available() {
        return None;
    }
    let uses_country = query
        .tokens
        .iter()
        .any(|token| matches!(token.term, Term::Country(_)));
    if uses_country {
        availability.explanation()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::rc::Rc;

    use super::*;

    type R = Result<(), Box<dyn std::error::Error>>;

    struct CountingDb {
        calls: Rc<Cell<usize>>,
        answer: Option<[u8; 2]>,
    }

    impl CountryDatabase for CountingDb {
        fn lookup_country(&self, _ip: IpAddr) -> Option<[u8; 2]> {
            self.calls.set(self.calls.get().saturating_add(1));
            self.answer
        }
    }

    fn ip(text: &str) -> Result<IpAddr, Box<dyn std::error::Error>> {
        Ok(text.parse()?)
    }

    #[test]
    fn local_ranges_map_to_local_without_touching_the_database() -> R {
        let calls = Rc::new(Cell::new(0));
        let mut lookup = CountryLookup::new(CountingDb {
            calls: Rc::clone(&calls),
            answer: Some(*b"DE"),
        });
        for address in [
            "10.1.2.3",
            "192.168.0.1",
            "172.16.5.5",
            "127.0.0.1",
            "169.254.1.1",
            "::1",
            "fe80::1",
            "fd00::1",
            "::ffff:192.168.1.1",
        ] {
            assert_eq!(
                lookup.resolve(ip(address)?),
                Some(Country::Local),
                "{address}"
            );
        }
        assert_eq!(calls.get(), 0, "the database must not be consulted");
        assert_eq!(
            lookup.cached_len(),
            0,
            "local answers stay out of the cache"
        );
        Ok(())
    }

    #[test]
    fn public_addresses_are_cached_once_each() -> R {
        let calls = Rc::new(Cell::new(0));
        let mut lookup = CountryLookup::new(CountingDb {
            calls: Rc::clone(&calls),
            answer: Some(*b"NL"),
        });
        let address = ip("93.184.216.34")?;
        assert_eq!(lookup.resolve(address), Some(Country::Code(*b"NL")));
        assert_eq!(lookup.resolve(address), Some(Country::Code(*b"NL")));
        assert_eq!(calls.get(), 1, "second lookup is served from the cache");
        assert_eq!(lookup.cached_len(), 1);
        Ok(())
    }

    #[test]
    fn cache_is_bounded_and_evicts_the_least_recently_used() -> R {
        let calls = Rc::new(Cell::new(0));
        let mut lookup = CountryLookup::new(CountingDb {
            calls: Rc::clone(&calls),
            answer: Some(*b"US"),
        });
        let address = |i: usize| -> Result<IpAddr, Box<dyn std::error::Error>> {
            let offset = u32::try_from(i)?;
            Ok(IpAddr::V4(Ipv4Addr::from(0x0808_0800_u32 + offset)))
        };
        let first = address(0)?;
        let second = address(1)?;
        for i in 0..CACHE_CAPACITY {
            assert_eq!(lookup.resolve(address(i)?), Some(Country::Code(*b"US")));
        }
        assert_eq!(lookup.cached_len(), CACHE_CAPACITY);
        assert_eq!(calls.get(), CACHE_CAPACITY);
        // Touch the oldest entry so the second becomes the least recent.
        assert_eq!(lookup.resolve(first), Some(Country::Code(*b"US")));
        assert_eq!(calls.get(), CACHE_CAPACITY);
        // One more distinct address evicts the least recently used entry.
        let extra = address(CACHE_CAPACITY)?;
        assert_eq!(lookup.resolve(extra), Some(Country::Code(*b"US")));
        assert_eq!(lookup.cached_len(), CACHE_CAPACITY);
        assert_eq!(calls.get(), CACHE_CAPACITY + 1);
        assert_eq!(lookup.resolve(first), Some(Country::Code(*b"US")));
        assert_eq!(calls.get(), CACHE_CAPACITY + 1, "first stayed cached");
        assert_eq!(lookup.resolve(second), Some(Country::Code(*b"US")));
        assert_eq!(calls.get(), CACHE_CAPACITY + 2, "second was evicted");
        Ok(())
    }

    #[test]
    fn unknown_public_addresses_are_cached_as_misses() -> R {
        let calls = Rc::new(Cell::new(0));
        let mut lookup = CountryLookup::new(CountingDb {
            calls: Rc::clone(&calls),
            answer: None,
        });
        let address = ip("203.0.113.9")?;
        assert_eq!(lookup.resolve(address), None);
        assert_eq!(lookup.resolve(address), None);
        assert_eq!(calls.get(), 1);
        // A mapped IPv6 loopback is still local.
        let loopback = IpAddr::V6(Ipv6Addr::LOCALHOST);
        assert_eq!(lookup.resolve(loopback), Some(Country::Local));
        assert_eq!(calls.get(), 1);
        Ok(())
    }

    #[test]
    fn disabled_country_query_explains_itself() {
        let query = Query::parse("country:de denied");
        let available = CountryAvailability::Available;
        assert_eq!(country_query_disabled(&query, &available), None);
        let disabled = CountryAvailability::Disabled(CountryUnavailable::FeatureDisabled);
        assert_eq!(
            country_query_disabled(&query, &disabled).as_deref(),
            Some("Country grouping needs the geoip feature")
        );
        let plain = Query::parse("app:firefox");
        assert_eq!(country_query_disabled(&plain, &disabled), None);
        assert!(!disabled.is_available());
        assert!(available.is_available());
        assert_eq!(available.explanation(), None);
        assert!(disabled.explanation().is_some());
    }
}

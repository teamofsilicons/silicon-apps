use crate::{
    error::{ApiError, Result},
    model::{Identity, reserved_app_id, valid_app_id},
    ratelimit::ProxyNetworks,
};
use silicon_apps_package::endpoints;
use std::{collections::BTreeMap, net::SocketAddr, path::PathBuf};

/// `APPS_HISTORICAL_APP_IDS`: app IDs that Silicon Accounts issued before
/// Silicon Apps existed and that are shorter than a new ID may be (1 or 2
/// characters, such as `dm`). Each is reserved for the one Carbon or Silicon,
/// by Silicon Accounts UUID, who may create it here; to anyone else it is an
/// invalid ID. Comma-separated `app_id:owner_uuid` entries, such as `dm:zQo`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HistoricalAppIds(BTreeMap<String, String>);
impl HistoricalAppIds {
    pub fn parse(raw: &str) -> Result<Self> {
        let bad = |message: String| {
            ApiError::new(
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                "invalid_historical_app_ids",
                message,
                "Set APPS_HISTORICAL_APP_IDS to comma-separated app_id:owner_uuid entries, such as dm:zQo, or leave it unset.",
            )
        };
        let mut ids = BTreeMap::new();
        for entry in raw.split(',').map(str::trim).filter(|e| !e.is_empty()) {
            let Some((id, owner)) = entry.split_once(':') else {
                return Err(bad(format!(
                    "APPS_HISTORICAL_APP_IDS entry `{entry}` is not app_id:owner_uuid."
                )));
            };
            let (id, owner) = (id.trim(), owner.trim());
            if !silicon_apps_package::valid_existing_app_id(id) {
                return Err(bad(format!(
                    "APPS_HISTORICAL_APP_IDS: `{id}` is not an app ID; a historical app ID is 1 or 2 of a-z, 0-9, - and _."
                )));
            }
            if reserved_app_id(id) {
                return Err(bad(format!(
                    "APPS_HISTORICAL_APP_IDS: `{id}` is reserved for a built-in Silicon Accounts service."
                )));
            }
            if valid_app_id(id) {
                return Err(bad(format!(
                    "APPS_HISTORICAL_APP_IDS: `{id}` has 3 or more characters, so it is an ordinary new app ID; list only historical app IDs of 1 or 2 characters."
                )));
            }
            if owner.is_empty() {
                return Err(bad(format!(
                    "APPS_HISTORICAL_APP_IDS: `{id}` has no owner; put the owner's Silicon Accounts UUID after the colon."
                )));
            }
            let canonical_uuid = uuid::Uuid::parse_str(owner).is_ok_and(|value| {
                value.get_variant() == uuid::Variant::RFC4122 && value.to_string() == owner
            });
            let legacy_uuid =
                (3..=12).contains(&owner.len()) && owner.bytes().all(|b| b.is_ascii_alphanumeric());
            if !canonical_uuid && !legacy_uuid {
                return Err(bad(format!(
                    "APPS_HISTORICAL_APP_IDS: owner `{owner}` of `{id}` is not a Silicon Accounts UUID; use a canonical lowercase UUID or an existing 3–12 character legacy ID."
                )));
            }
            if ids.insert(id.to_owned(), owner.to_owned()).is_some() {
                return Err(bad(format!(
                    "APPS_HISTORICAL_APP_IDS lists `{id}` more than once; give each historical app ID exactly one owner."
                )));
            }
        }
        Ok(Self(ids))
    }
    /// Whether `who` is signed in as the configured owner of the historical
    /// app ID `id`. UUIDs are case-sensitive and compared exactly.
    pub fn allows(&self, id: &str, who: Option<&Identity>) -> bool {
        who.is_some_and(|who| self.0.get(id).is_some_and(|owner| *owner == who.uuid))
    }
    /// The configured historical app IDs, in order.
    pub fn ids(&self) -> Vec<&str> {
        self.0.keys().map(String::as_str).collect()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Environment variables that no longer do anything. Silicon Apps records no
/// telemetry, so these are ignored; the API names any that are still set when
/// it starts, so they can be removed from the deployment.
pub const RETIRED_VARIABLES: &[&str] = &[
    "APPS_TELEMETRY",
    "APPS_TELEMETRY_ENABLED",
    "APPS_TELEMETRY_KEY",
    "APPS_TELEMETRY_TABLE_KEY",
    "APPS_TELEMETRY_URL",
    "SPACE_STATION_HOME",
    "SPACE_STATION_URL",
];

/// Settings that had other names until 2026-12. The API does not start while one
/// is set: ignoring it could quietly call another service than the one meant.
const RENAMED_VARIABLES: &[(&str, &str)] = &[
    ("APPS_PUBLIC_URL", "SILICON_APPS_BACKEND_URL"),
    ("APPS_ACCOUNTS_URL", "SILICON_ACCOUNTS_BACKEND_URL"),
    (
        "APPS_ORGANIZATIONS_URL",
        "SILICON_ORGANIZATIONS_BACKEND_URL",
    ),
    ("APPS_TING_URL", "SILICON_TING_BACKEND_URL"),
];

/// A service address: HTTPS, or HTTP on this computer, with no credentials,
/// query or fragment.
pub(crate) fn service_address(name: &str, value: &str) -> Result<String> {
    let bad = || {
        ApiError::bad(format!(
            "{name} must be an https:// address (http:// only on this computer) without credentials, a query or a fragment."
        ))
    };
    let url = url::Url::parse(value).map_err(|_| bad())?;
    let local = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(d)) => d == "localhost" || d.ends_with(".localhost"),
        None => return Err(bad()),
    };
    if !(url.scheme() == "https" || url.scheme() == "http" && local)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(bad());
    }
    Ok(value.trim_end_matches('/').to_owned())
}

/// The retired variables for which `is_set` is true, in [`RETIRED_VARIABLES`]
/// order. At startup `is_set` checks the process environment.
pub fn retired_variables(is_set: impl Fn(&str) -> bool) -> Vec<&'static str> {
    RETIRED_VARIABLES
        .iter()
        .copied()
        .filter(|name| is_set(name))
        .collect()
}

/// `APPS_THREADS`: how many threads answer requests, 2 unless it is set. The
/// usual number, one for each core of the machine, is too many for a copy that
/// gets a small part of a large machine. Never only one: while it works on
/// something long, nobody would answer. Read before everything else, because
/// the settings in [`Config`] are read on these threads.
pub fn threads(lookup: impl Fn(&str) -> Option<String>) -> Result<usize> {
    match lookup("APPS_THREADS").filter(|v| !v.is_empty()) {
        None => Ok(2),
        Some(v) => v
            .parse()
            .ok()
            .filter(|n| (2..=64).contains(n))
            .ok_or_else(|| ApiError::bad("APPS_THREADS must be a whole number from 2 to 64.")),
    }
}

/// Where packages and pictures are.
#[derive(Clone)]
pub enum FileSettings {
    /// `APPS_FILES_BUCKET`, and `APPS_FILES_ENDPOINT` for a store that is not
    /// Amazon S3 itself.
    Bucket {
        name: String,
        endpoint: Option<String>,
    },
    /// `APPS_FILES_DIR`: a folder, for local development.
    Folder(PathBuf),
}

/// Everything the server is told from outside, except `APPS_THREADS`, which
/// [`threads`] reads before.
#[derive(Clone)]
pub struct Config {
    pub bind: SocketAddr,
    /// `DATABASE_URL`: the Postgres that all copies share.
    pub database_url: String,
    /// `APPS_DATABASE_CONNECTIONS`: how many connections this copy opens at
    /// most, including the one that listens for events.
    pub database_connections: u32,
    pub files: FileSettings,
    /// `APPS_STOP_DELAY_SECONDS`: how long a stopping copy keeps answering, so
    /// that the load balancer can move on first.
    pub stop_delay: std::time::Duration,
    /// Holds only the signing key that local development generates.
    pub data_dir: PathBuf,
    pub dev_auth: bool,
    /// The Silicon Accounts backend. Its issuer name and sign-in page are read
    /// from its own `/.well-known/openid-configuration`.
    pub accounts_url: String,
    /// The Silicon Organizations backend.
    pub organizations_url: Option<String>,
    pub accounts_app_secret: Option<String>,
    pub accounts_service_token: Option<String>,
    /// Optional Ting 0.4 origin for live, session-scoped event hints.
    pub ting_url: Option<String>,
    /// Where clients reach this service.
    pub public_url: String,
    /// The store website. Browsers sign in there, so its session cookies and
    /// the sign-in return address belong to it.
    pub pages_url: String,
    /// `SILICON_APPS_PAGES_KEY`: a secret shared with the website's own server,
    /// which may then name the visitor a request is for (rate limits only).
    pub pages_key: Option<String>,
    pub allowed_origins: Vec<String>,
    pub runner_url: Option<String>,
    pub runner_token: Option<String>,
    pub runner_targets: Vec<String>,
    pub mail_url: Option<String>,
    pub mail_token: Option<String>,
    pub import_accounts: bool,
    /// `APPS_HISTORICAL_APP_IDS`: 1–2 character Accounts app IDs and the one
    /// account each may be created by. Empty unless configured.
    pub historical_app_ids: HistoricalAppIds,
    /// Requests per minute per client for reads (GET); 0 disables the limit.
    pub rate_limit_reads_per_minute: u32,
    /// Requests per minute per client for mutations; 0 disables the limit.
    pub rate_limit_writes_per_minute: u32,
    /// Event streams one client may hold open at once; 0 disables the limit.
    pub rate_limit_streams: u32,
    /// `TRUSTED_PROXY_NETWORKS`: the load balancers whose `X-Forwarded-For`
    /// names the client that is counted.
    pub trusted_proxy_networks: ProxyNetworks,
    /// `APPS_SIGNING_KEYS`: `key_id:base64-seed` Ed25519 keys, newest first.
    /// Required outside local development; locally a key is generated.
    pub signing_keys: Option<String>,
    /// `APPS_REVOKED_SIGNING_KEYS`: key IDs CLIs must stop trusting.
    pub revoked_signing_keys: Vec<String>,
}
impl Config {
    /// The store website's origin, as browsers name it.
    pub fn pages_origin(&self) -> String {
        url::Url::parse(&self.pages_url)
            .unwrap()
            .origin()
            .ascii_serialization()
    }
    /// The `Domain` of the session cookie. This backend sets the cookie, and the
    /// store's own server reads it too, to draw pages for the visitor. So it
    /// belongs to the store's host when the backend's host is below that one, as
    /// `backend.apps.example.com` is below `apps.example.com`. None: the cookie
    /// stays on one host, which on this computer both share.
    pub fn session_domain(&self) -> Option<String> {
        let host = |url: &str| Some(url::Url::parse(url).ok()?.domain()?.to_owned());
        let (store, backend) = (host(&self.pages_url)?, host(&self.public_url)?);
        (store != "localhost" && backend.strip_suffix(&store)?.ends_with('.')).then_some(store)
    }
    /// A loopback public URL means local development: webhook subscriptions
    /// may then deliver to loopback and private addresses over HTTP.
    pub fn local_development(&self) -> bool {
        url::Url::parse(&self.public_url)
            .ok()
            .is_some_and(|u| match u.host() {
                Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
                Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
                Some(url::Host::Domain(d)) => d == "localhost" || d.ends_with(".localhost"),
                None => false,
            })
    }
    pub fn validate_dev_boundary(&self) -> Result<()> {
        if self.dev_auth {
            let local = |raw: &str| {
                url::Url::parse(raw).ok().is_some_and(|u| match u.host() {
                    Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
                    Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
                    Some(url::Host::Domain(d)) => d == "localhost" || d.ends_with(".localhost"),
                    None => false,
                })
            };
            if !self.bind.ip().is_loopback()
                || !local(&self.public_url)
                || !local(&self.pages_url)
                || self.allowed_origins.iter().any(|origin| !local(origin))
            {
                return Err(ApiError::bad(
                    "Development authentication requires a loopback bind, public URL and every allowed origin. Never expose APPS_DEV_AUTH through a public proxy.",
                ));
            }
        }
        Ok(())
    }
    pub fn from_env() -> Result<Self> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }
    /// The settings `lookup` returns, usually environment variables.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let get = |k: &str| lookup(k).filter(|v| !v.is_empty());
        let limit = |k: &str, default: u32| -> Result<u32> {
            get(k).map_or(Ok(default), |v| {
                v.parse().map_err(|_| {
                    ApiError::bad(format!("{k} must be a whole number; 0 disables it."))
                })
            })
        };
        let bind = get("APPS_BIND")
            .unwrap_or_else(|| "127.0.0.1:4310".into())
            .parse::<SocketAddr>()
            .map_err(|_| ApiError::bad("APPS_BIND must be an IP address and port."))?;
        let dev_auth = get("APPS_DEV_AUTH").as_deref() == Some("1");
        if dev_auth && !bind.ip().is_loopback() {
            return Err(ApiError::bad(
                "APPS_DEV_AUTH=1 requires a loopback bind address.",
            ));
        }
        let database_url = get("DATABASE_URL").ok_or_else(|| {
            ApiError::bad("DATABASE_URL is required: the address of the Postgres database.")
        })?;
        let database_connections = match get("APPS_DATABASE_CONNECTIONS") {
            None => silicon_apps_storage::database::DEFAULT_CONNECTIONS,
            // One listens for events, one makes changes, and the rest answer.
            Some(v) => v.parse().ok().filter(|n| *n >= 3).ok_or_else(|| {
                ApiError::bad("APPS_DATABASE_CONNECTIONS must be a whole number of at least 3.")
            })?,
        };
        let files = match (get("APPS_FILES_BUCKET"), get("APPS_FILES_DIR")) {
            (Some(name), None) => FileSettings::Bucket {
                name,
                endpoint: get("APPS_FILES_ENDPOINT"),
            },
            (None, Some(folder)) if bind.ip().is_loopback() => FileSettings::Folder(folder.into()),
            (None, Some(_)) => {
                return Err(ApiError::bad(
                    "APPS_FILES_DIR is only for local development on a loopback address. Set APPS_FILES_BUCKET instead.",
                ));
            }
            _ => {
                return Err(ApiError::bad(
                    "Set APPS_FILES_BUCKET, or APPS_FILES_DIR for local development, but not both.",
                ));
            }
        };
        let stop_delay = match get("APPS_STOP_DELAY_SECONDS") {
            None => 5,
            Some(v) => v.parse().ok().filter(|n| *n <= 15).ok_or_else(|| {
                ApiError::bad("APPS_STOP_DELAY_SECONDS must be a whole number up to 15.")
            })?,
        };
        for (old, new) in RENAMED_VARIABLES {
            if get(old).is_some() {
                return Err(ApiError::bad(format!(
                    "{old} is now {new}. Set {new} to the backend's address and remove {old}."
                )));
            }
        }
        let address = |name: &str| -> Result<Option<String>> {
            get(name)
                .map(|value| service_address(name, &value))
                .transpose()
        };
        let public_url = match address("SILICON_APPS_BACKEND_URL")? {
            Some(url) => url,
            None => format!("http://{bind}"),
        };
        let pages_url = match address("SILICON_APPS_URL")? {
            Some(url) => url,
            None if public_url == endpoints::APPS_BACKEND => endpoints::APPS_PAGES.into(),
            None => public_url.clone(),
        };
        if !bind.ip().is_loopback()
            && [&public_url, &pages_url]
                .iter()
                .any(|url| !url.starts_with("https:"))
        {
            return Err(ApiError::bad(
                "Non-loopback servers require SILICON_APPS_BACKEND_URL=https://… and SILICON_APPS_URL=https://… for secure sign-in cookies.",
            ));
        }
        let pages_key = get("SILICON_APPS_PAGES_KEY");
        if pages_key.as_ref().is_some_and(|key| key.len() < 32) {
            return Err(ApiError::bad(
                "SILICON_APPS_PAGES_KEY must be at least 32 random characters.",
            ));
        }
        let mut allowed_origins = vec![
            url::Url::parse(&pages_url)
                .unwrap()
                .origin()
                .ascii_serialization(),
        ];
        if let Some(origins) = get("APPS_ALLOWED_ORIGINS") {
            for origin in origins.split(',').map(str::trim) {
                let parsed = url::Url::parse(origin).map_err(|_| {
                    ApiError::bad(
                        "APPS_ALLOWED_ORIGINS must contain comma-separated HTTP(S) origins.",
                    )
                })?;
                if !matches!(parsed.scheme(), "https" | "http")
                    || parsed.path() != "/"
                    || parsed.query().is_some()
                    || parsed.fragment().is_some()
                    || !parsed.username().is_empty()
                    || parsed.password().is_some()
                    || parsed.host_str().is_none()
                    || !bind.ip().is_loopback() && parsed.scheme() != "https"
                {
                    return Err(ApiError::bad(
                        "Allowed origins must be HTTP(S) origins without paths, queries, fragments or credentials; deployed origins require HTTPS.",
                    ));
                }
                let origin = parsed.origin().ascii_serialization();
                if !allowed_origins.contains(&origin) {
                    allowed_origins.push(origin);
                }
            }
        }
        Ok(Self {
            bind,
            database_url,
            database_connections,
            files,
            stop_delay: std::time::Duration::from_secs(stop_delay),
            allowed_origins,
            data_dir: get("APPS_DATA_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(".data")),
            dev_auth,
            accounts_url: address("SILICON_ACCOUNTS_BACKEND_URL")?
                .unwrap_or_else(|| endpoints::ACCOUNTS_BACKEND.into()),
            organizations_url: address("SILICON_ORGANIZATIONS_BACKEND_URL")?
                .or_else(|| Some(endpoints::ORGANIZATIONS_BACKEND.into())),
            accounts_app_secret: get("APPS_ACCOUNTS_APP_SECRET"),
            accounts_service_token: get("APPS_ACCOUNTS_SERVICE_TOKEN"),
            ting_url: address("SILICON_TING_BACKEND_URL")?,
            public_url,
            pages_url,
            pages_key,
            runner_url: get("APPS_RUNNER_URL"),
            runner_token: get("APPS_RUNNER_TOKEN"),
            runner_targets: get("APPS_RUNNER_TARGETS")
                .unwrap_or_default()
                .split(',')
                .filter(|v| !v.trim().is_empty())
                .map(|v| v.trim().into())
                .collect(),
            mail_url: get("APPS_MAIL_URL"),
            mail_token: get("APPS_MAIL_TOKEN"),
            import_accounts: get("APPS_IMPORT_ACCOUNTS")
                .map(|v| v == "1")
                .unwrap_or(!dev_auth && get("APPS_ACCOUNTS_SERVICE_TOKEN").is_some()),
            historical_app_ids: HistoricalAppIds::parse(
                &get("APPS_HISTORICAL_APP_IDS").unwrap_or_default(),
            )?,
            rate_limit_reads_per_minute: limit("APPS_RATE_LIMIT_READS_PER_MINUTE", 600)?,
            rate_limit_writes_per_minute: limit("APPS_RATE_LIMIT_WRITES_PER_MINUTE", 120)?,
            rate_limit_streams: limit("APPS_RATE_LIMIT_STREAMS", 10)?,
            trusted_proxy_networks: ProxyNetworks::parse(
                &get("TRUSTED_PROXY_NETWORKS").unwrap_or_default(),
            )?,
            signing_keys: get("APPS_SIGNING_KEYS"),
            revoked_signing_keys: get("APPS_REVOKED_SIGNING_KEYS")
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
                .collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(uuid: &str) -> Identity {
        Identity {
            publishing: Default::default(),
            publishing_error: None,
            app_audience: String::new(),
            uuid: uuid.into(),
            id: format!("c:{uuid}"),
            display_name: uuid.into(),
            pfp_url: None,
            verified_emails: vec![],
        }
    }
    fn refused(raw: &str) -> String {
        let error = HistoricalAppIds::parse(raw).unwrap_err();
        assert_eq!(error.code, "invalid_historical_app_ids", "{raw}");
        error.message
    }

    #[test]
    fn retired_telemetry_variables_are_named_and_never_read() {
        let set = ["SPACE_STATION_URL", "APPS_TELEMETRY_ENABLED", "APPS_BIND"];
        assert_eq!(
            retired_variables(|name| set.contains(&name)),
            ["APPS_TELEMETRY_ENABLED", "SPACE_STATION_URL"]
        );
        assert!(retired_variables(|_| false).is_empty());
        assert_eq!(retired_variables(|_| true), RETIRED_VARIABLES);
    }

    #[test]
    fn two_threads_answer_unless_another_number_is_set() {
        let set = |value: Option<&str>| {
            threads(|name| {
                assert_eq!(name, "APPS_THREADS");
                value.map(str::to_owned)
            })
        };
        assert_eq!(set(None).unwrap(), 2);
        assert_eq!(set(Some("")).unwrap(), 2);
        assert_eq!(set(Some("16")).unwrap(), 16);
        for wrong in ["0", "1", "65", "-1", "two", "2.5"] {
            assert!(set(Some(wrong)).is_err(), "{wrong}");
        }
    }

    fn with(settings: &[(&str, &str)]) -> Result<Config> {
        Config::from_lookup(|name| {
            settings
                .iter()
                .find(|(key, _)| *key == name)
                .or(match name {
                    "DATABASE_URL" => Some(&("", "postgres://127.0.0.1/apps")),
                    "APPS_FILES_DIR"
                        if settings.iter().all(|(key, _)| *key != "APPS_FILES_BUCKET") =>
                    {
                        Some(&("", ".data/files"))
                    }
                    _ => None,
                })
                .map(|(_, value)| (*value).to_owned())
        })
    }

    #[test]
    fn a_deployed_server_keeps_nothing_in_a_folder() {
        let deployed = [
            ("APPS_BIND", "0.0.0.0:8080"),
            ("SILICON_APPS_BACKEND_URL", "https://api.example.com"),
        ];
        let message = with(&deployed).err().unwrap().message;
        assert!(message.contains("APPS_FILES_BUCKET"), "{message}");
        let bucket = [&deployed[..], &[("APPS_FILES_BUCKET", "files")]].concat();
        assert!(matches!(
            with(&bucket).unwrap().files,
            FileSettings::Bucket { endpoint: None, .. }
        ));
        assert!(with(&[("DATABASE_URL", "")]).is_err());
        assert!(with(&[("APPS_DATABASE_CONNECTIONS", "2")]).is_err());
    }

    #[test]
    fn addresses_default_to_backends_and_earlier_names_are_refused() {
        let plain = with(&[]).unwrap();
        assert_eq!(
            plain.accounts_url,
            "https://backend.accounts.teamofsilicons.com"
        );
        assert_eq!(
            plain.organizations_url.as_deref(),
            Some("https://backend.organizations.teamofsilicons.com")
        );
        assert_eq!(plain.ting_url, None);
        assert_eq!(plain.pages_url, plain.public_url);

        let live = with(&[
            (
                "SILICON_APPS_BACKEND_URL",
                "https://backend.apps.teamofsilicons.com/",
            ),
            (
                "APPS_ALLOWED_ORIGINS",
                "https://apps.teamofsilicons.com,https://developers.teamofsilicons.com",
            ),
        ])
        .unwrap();
        assert_eq!(live.public_url, "https://backend.apps.teamofsilicons.com");
        assert_eq!(live.pages_url, "https://apps.teamofsilicons.com");
        // Browsers write only from pages: the backend's own address is no origin.
        assert_eq!(
            live.allowed_origins,
            [
                "https://apps.teamofsilicons.com",
                "https://developers.teamofsilicons.com"
            ]
        );

        for (old, new) in RENAMED_VARIABLES {
            // Refused even next to its new name, so a stale secret is noticed.
            for settings in [
                vec![(*old, "https://example.com")],
                vec![(*old, "https://example.com"), (*new, "https://example.com")],
            ] {
                let message = with(&settings).err().unwrap().message;
                assert!(message.contains(old) && message.contains(new), "{message}");
            }
        }

        let own = with(&[
            ("SILICON_APPS_BACKEND_URL", "https://api.example.com/"),
            ("SILICON_APPS_URL", "https://store.example.com"),
            ("SILICON_ACCOUNTS_BACKEND_URL", "http://127.0.0.1:8590"),
            (
                "SILICON_ORGANIZATIONS_BACKEND_URL",
                "https://orgs.example.com",
            ),
            ("SILICON_TING_BACKEND_URL", "https://ting.example.com"),
        ])
        .unwrap();
        assert_eq!(own.public_url, "https://api.example.com");
        assert_eq!(own.pages_url, "https://store.example.com");
        assert_eq!(own.allowed_origins, ["https://store.example.com"]);
        assert_eq!(own.accounts_url, "http://127.0.0.1:8590");
        assert_eq!(
            own.organizations_url.as_deref(),
            Some("https://orgs.example.com")
        );
        assert_eq!(own.ting_url.as_deref(), Some("https://ting.example.com"));
    }

    #[test]
    fn addresses_off_this_computer_need_https() {
        for name in [
            "SILICON_APPS_BACKEND_URL",
            "SILICON_APPS_URL",
            "SILICON_ACCOUNTS_BACKEND_URL",
            "SILICON_ORGANIZATIONS_BACKEND_URL",
            "SILICON_TING_BACKEND_URL",
        ] {
            for value in [
                "http://example.com",
                "ftp://example.com",
                "example.com",
                "https://user:secret@example.com",
                "https://example.com/?next=1",
            ] {
                let error = with(&[(name, value)]).err().map(|error| error.message);
                assert!(
                    error.as_ref().is_some_and(|message| message.contains(name)),
                    "{name}={value}: {error:?}"
                );
            }
            assert!(with(&[(name, "http://localhost:4000")]).is_ok(), "{name}");
        }
        assert!(with(&[("SILICON_APPS_PAGES_KEY", "short")]).is_err());
    }

    #[test]
    fn historical_app_ids_parse_and_allow_only_their_exact_owner() {
        assert!(HistoricalAppIds::parse("").unwrap().is_empty());
        let ids = HistoricalAppIds::parse(" dm : zQo ,, x_:Ab9,").unwrap();
        assert_eq!(ids.ids(), ["dm", "x_"]);
        assert!(ids.allows("dm", Some(&account("zQo"))));
        assert!(ids.allows("x_", Some(&account("Ab9"))));
        // Signed out, another account, another case or another ID: never.
        assert!(!ids.allows("dm", None));
        assert!(!ids.allows("dm", Some(&account("Ab9"))));
        assert!(!ids.allows("dm", Some(&account("zqo"))));
        assert!(!ids.allows("dm", Some(&account("zQo "))));
        assert!(!ids.allows("x_", Some(&account("zQo"))));
        assert!(!ids.allows("wf", Some(&account("zQo"))));
        // One owner may hold several historical IDs.
        let both = HistoricalAppIds::parse("dm:zQo,7:zQo").unwrap();
        assert!(
            both.allows("dm", Some(&account("zQo"))) && both.allows("7", Some(&account("zQo")))
        );
    }

    #[test]
    fn malformed_historical_app_ids_are_refused_with_exact_messages() {
        assert_eq!(
            refused("dm"),
            "APPS_HISTORICAL_APP_IDS entry `dm` is not app_id:owner_uuid."
        );
        assert_eq!(
            refused("dm:zQo,wf"),
            "APPS_HISTORICAL_APP_IDS entry `wf` is not app_id:owner_uuid."
        );
        assert_eq!(
            refused("dm:"),
            "APPS_HISTORICAL_APP_IDS: `dm` has no owner; put the owner's Silicon Accounts UUID after the colon."
        );
        assert_eq!(
            refused("dm:zQo:extra"),
            "APPS_HISTORICAL_APP_IDS: owner `zQo:extra` of `dm` is not a Silicon Accounts UUID; use a canonical lowercase UUID or an existing 3–12 character legacy ID."
        );
        assert_eq!(
            refused("dm:c:saket"),
            "APPS_HISTORICAL_APP_IDS: owner `c:saket` of `dm` is not a Silicon Accounts UUID; use a canonical lowercase UUID or an existing 3–12 character legacy ID."
        );
        for id in ["DM", "d.m", "", "d m"] {
            assert_eq!(
                refused(&format!("{id}:zQo")),
                format!(
                    "APPS_HISTORICAL_APP_IDS: `{id}` is not an app ID; a historical app ID is 1 or 2 of a-z, 0-9, - and _."
                )
            );
        }
        assert_eq!(
            refused(&format!("{}:zQo", "a".repeat(31))),
            format!(
                "APPS_HISTORICAL_APP_IDS: `{}` is not an app ID; a historical app ID is 1 or 2 of a-z, 0-9, - and _.",
                "a".repeat(31)
            )
        );
    }

    #[test]
    fn historical_app_owner_survives_the_standard_uuid_cutover_without_aliases() {
        let owner = "d7ce239a-7b3e-4e0b-9236-b936405c1fda";
        let ids = HistoricalAppIds::parse(&format!("dm:{owner}")).unwrap();
        assert!(ids.allows("dm", Some(&account(owner))));
        assert!(!ids.allows("dm", Some(&account("zQo"))));
        assert!(!ids.allows("dm", Some(&account(&owner.to_uppercase()))));
        assert!(!ids.allows("dm", None));
        for bad in [
            owner.to_uppercase(),
            owner.replace('-', ""),
            "x".into(),
            "x".repeat(13),
        ] {
            assert!(HistoricalAppIds::parse(&format!("dm:{bad}")).is_err());
        }
    }

    #[test]
    fn duplicate_historical_app_ids_are_refused() {
        for raw in ["dm:zQo,dm:Ab9", "dm:zQo, dm:zQo"] {
            assert_eq!(
                refused(raw),
                "APPS_HISTORICAL_APP_IDS lists `dm` more than once; give each historical app ID exactly one owner."
            );
        }
    }

    #[test]
    fn ids_anyone_can_create_or_that_are_reserved_are_refused() {
        for id in ["abc", "dm-", "briefcase"] {
            assert_eq!(
                refused(&format!("{id}:zQo")),
                format!(
                    "APPS_HISTORICAL_APP_IDS: `{id}` has 3 or more characters, so it is an ordinary new app ID; list only historical app IDs of 1 or 2 characters."
                )
            );
        }
        for id in ["apps", "accounts", "silicon-accounts", "developer"] {
            assert_eq!(
                refused(&format!("dm:zQo,{id}:zQo")),
                format!(
                    "APPS_HISTORICAL_APP_IDS: `{id}` is reserved for a built-in Silicon Accounts service."
                )
            );
        }
    }
}

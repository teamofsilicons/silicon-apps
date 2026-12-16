use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub const APP_ID: &str = "silicon-apps";
/// Read-only Accounts audience for catalog use through a Silicon Interface.
pub const CATALOG_AUDIENCE: &str = "silicon-apps-catalog";

pub use silicon_apps_package::{REQUIRED_RELEASE_TARGETS, TARGETS, missing_required_targets};
/// A required target left out of a release needs a public reason of this many characters.
pub const UNSUPPORTED_REASON_CHARS: std::ops::RangeInclusive<usize> = 200..=1000;
pub const COMMANDS: [&str; 3] = ["--help", "accounts --json", "login status --json"];
pub fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}
pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Identity {
    /// Live server-derived membership, never read from caller JSON or persisted.
    #[serde(skip)]
    pub publishing: silicon_publishing_policy::Context,
    #[serde(skip)]
    pub publishing_error: Option<String>,
    #[serde(skip)]
    pub app_audience: String,
    pub uuid: String,
    pub id: String,
    #[serde(default)]
    pub display_name: String,
    /// A granted photo; omitted refresh fields preserve the last known value.
    /// An explicit empty value clears it.
    #[serde(default)]
    pub pfp_url: Option<String>,
    #[serde(default)]
    pub verified_emails: Vec<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Author {
    pub uuid: String,
    pub id: String,
    pub display_name: String,
    #[serde(default)]
    pub pfp_url: Option<String>,
    pub joined_at: String,
}
impl Author {
    pub fn from_identity(i: &Identity) -> Self {
        Self {
            uuid: i.uuid.clone(),
            id: i.id.clone(),
            display_name: i.display_name.clone(),
            pfp_url: i.pfp_url.clone().filter(|url| !url.trim().is_empty()),
            joined_at: now(),
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Review {
    pub uuid: String,
    pub id: String,
    pub rating: u8,
    pub text: String,
    pub updated_at: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Invite {
    pub id: String,
    pub app_id: String,
    pub to: String,
    pub account_uuid: Option<String>,
    pub status: String,
    pub created_at: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Release {
    pub id: String,
    pub app_id: String,
    pub channel: String,
    pub version: String,
    pub package_ids: Vec<String>,
    pub notes: String,
    pub created_at: String,
    pub promoted_from: Option<String>,
    /// Why each required target left out of this release is not supported, by
    /// target. Shown publicly on the app page and in the CLI.
    #[serde(default)]
    pub unsupported_targets: BTreeMap<String, String>,
    /// The API's signature over each package's release manifest, by package ID.
    #[serde(default)]
    pub signatures: BTreeMap<String, ReleaseSignature>,
    /// Every package in this release also carries a valid author signature.
    #[serde(default)]
    pub signed_by_author: bool,
    /// Set when an author withdrew this release; it is then never served.
    #[serde(default)]
    pub withdrawn: Option<Withdrawal>,
}
impl Release {
    pub fn is_withdrawn(&self) -> bool {
        self.withdrawn.is_some()
    }
}
/// Required targets that have neither a package nor a reason in a release.
pub fn uncovered_targets<'a>(
    targets: impl IntoIterator<Item = &'a str>,
    unsupported: &BTreeMap<String, String>,
) -> Vec<&'static str> {
    missing_required_targets(targets)
        .into_iter()
        .filter(|target| !unsupported.contains_key(*target))
        .collect()
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReleaseSignature {
    pub key_id: String,
    pub algorithm: String,
    /// Base64 Ed25519 signature over the release manifest message.
    pub signature: String,
    pub install_script_sha256: Option<String>,
    pub signed_at: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Withdrawal {
    pub at: String,
    pub by_uuid: String,
    pub by_id: String,
    pub reason: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InstallScriptInfo {
    pub path: String,
    pub sha256: String,
    pub size: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AuthorSignature {
    pub key_id: String,
    pub algorithm: String,
    /// Base64 Ed25519 public key the signature verifies with.
    pub public_key: String,
    /// Base64 Ed25519 signature over the author package message.
    pub signature: String,
    pub signer_uuid: String,
    pub signer_id: String,
    pub signed_at: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Package {
    pub id: String,
    pub target: String,
    pub sha256: String,
    pub size: u64,
    pub command: String,
    pub validation: Vec<Value>,
    pub created_at: String,
    /// The install script this target runs, when it has one.
    #[serde(default)]
    pub install_script: Option<InstallScriptInfo>,
    /// Whether Apps has read this package's install script information.
    /// Packages uploaded before signing existed are read once at startup.
    #[serde(default)]
    pub inspected: bool,
    /// The uploading author's own signature, when they signed the package.
    #[serde(default)]
    pub author_signature: Option<AuthorSignature>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct History {
    pub id: String,
    pub at: String,
    pub actor_uuid: String,
    pub kind: String,
    pub data: Value,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct App {
    /// Deletion hides distribution immediately; restore is available for 30 days.
    #[serde(default)]
    pub deleted_at: Option<String>,
    #[serde(default)]
    pub organization_id: Option<String>,
    #[serde(default)]
    pub author_organizations: Vec<String>,
    #[serde(default)]
    pub organization_name: Option<String>,
    #[serde(default)]
    pub organization_logo_url: Option<String>,
    #[serde(default)]
    pub organization_access: silicon_publishing_policy::ResourcePolicy,
    /// Author-defined defaults; never include them in public catalog views.
    #[serde(default)]
    pub user_storage: Option<crate::user_storage::Schema>,
    pub app_id: String,
    pub name: String,
    pub description: String,
    /// One plain-text line for store cards. Apps published before taglines existed have none.
    #[serde(default)]
    pub tagline: String,
    pub logo: String,
    #[serde(default)]
    pub logo_alt: String,
    pub banner: String,
    #[serde(default)]
    pub banner_alt: String,
    pub tags: Vec<String>,
    pub visibility: String,
    pub domains: Vec<String>,
    pub account_ids: Vec<String>,
    pub access_uuids: Vec<String>,
    pub links: Value,
    /// Existing catalog entries predate interface metadata and remain grandfathered.
    #[serde(default)]
    pub interface_documentation_required: bool,
    #[serde(default)]
    pub interface_api_documentation_url: Option<String>,
    #[serde(default)]
    pub interface_use_cases: Option<Vec<Value>>,
    #[serde(default)]
    pub interface_license: Option<Value>,
    pub carousel: Vec<Value>,
    pub published: bool,
    pub setup_step: u8,
    pub created_at: String,
    pub updated_at: String,
    pub authors: Vec<Author>,
    pub admin_uuid: String,
    #[serde(default)]
    pub mcp: Option<silicon_apps_package::McpListing>,
    #[serde(default)]
    pub friendliness: crate::friendliness::Friendliness,
    pub packages: Vec<Package>,
    pub releases: Vec<Release>,
    pub reviews: Vec<Review>,
    pub installs: u64,
    pub history: Vec<History>,
    pub secret_hash: String,
}
impl App {
    pub fn permits(
        &self,
        who: Option<&Identity>,
        permission: silicon_publishing_policy::Permission,
    ) -> bool {
        if who.is_some_and(|identity| identity.app_audience == CATALOG_AUDIENCE) {
            return false;
        }
        if who.is_some_and(|i| {
            i.publishing.author_allows(
                &self.author_organizations,
                silicon_publishing_policy::ResourceKind::Apps,
                permission,
            )
        }) {
            return true;
        }
        match &self.organization_id {
            Some(org) => who.is_some_and(|i| {
                i.publishing.allows(
                    org,
                    silicon_publishing_policy::ResourceKind::Apps,
                    &self.organization_access,
                    permission,
                )
            }),
            None => match permission {
                silicon_publishing_policy::Permission::Manage => {
                    who.is_some_and(|i| i.uuid == self.admin_uuid)
                }
                _ => who.is_some_and(|i| self.authors.iter().any(|a| a.uuid == i.uuid)),
            },
        }
    }
    pub fn uses_organization_permissions(&self, who: Option<&Identity>) -> bool {
        self.organization_id.is_some()
            || (!self.author_organizations.is_empty()
                && !who.is_some_and(|i| self.authors.iter().any(|a| a.uuid == i.uuid)))
    }
    pub fn is_author(&self, who: Option<&Identity>) -> bool {
        self.permits(who, silicon_publishing_policy::Permission::Read)
    }
    pub fn is_admin(&self, who: Option<&Identity>) -> bool {
        self.permits(who, silicon_publishing_policy::Permission::Manage)
    }
    pub fn visible(&self, who: Option<&Identity>) -> bool {
        if self.deleted_at.is_some() {
            return false;
        }
        if self.is_author(who) {
            return true;
        }
        if !self.published {
            return false;
        }
        if self.visibility == "public" {
            return true;
        }
        if let Some(org) = &self.organization_id {
            return who.is_some_and(|i| {
                i.publishing.audience_allows(
                    org,
                    silicon_publishing_policy::ResourceKind::Apps,
                    &self.organization_access,
                )
            });
        }
        who.is_some_and(|i| {
            self.access_uuids.contains(&i.uuid)
                || i.verified_emails.iter().any(|email| {
                    email.rsplit_once('@').is_some_and(|(_, d)| {
                        self.domains
                            .iter()
                            .any(|allowed| allowed.eq_ignore_ascii_case(d))
                    })
                })
        })
    }
    /// The newest release on a channel that has not been withdrawn.
    pub fn latest(&self, channel: &str) -> Option<&Release> {
        self.releases
            .iter()
            .filter(|r| r.channel == channel && !r.is_withdrawn())
            .max_by_key(|r| version_tuple(&r.version).unwrap_or_default())
    }
    /// Withdrawn releases, newest first, as the app page and resolve show them.
    pub fn withdrawn(&self, channel: Option<&str>) -> Vec<Value> {
        let mut items: Vec<&Release> = self
            .releases
            .iter()
            .filter(|r| r.is_withdrawn() && channel.is_none_or(|c| c == r.channel))
            .collect();
        items.sort_by_key(|r| std::cmp::Reverse(version_tuple(&r.version).unwrap_or_default()));
        items
            .into_iter()
            .map(|r| {
                let w = r.withdrawn.as_ref().unwrap();
                json!({"release_id":r.id,"version":r.version,"channel":r.channel,"reason":w.reason,"withdrawn_at":w.at,"withdrawn_by":w.by_id})
            })
            .collect()
    }
    pub fn rating(&self) -> Option<f64> {
        if self.reviews.is_empty() {
            None
        } else {
            Some(
                self.reviews.iter().map(|r| r.rating as f64).sum::<f64>()
                    / self.reviews.len() as f64,
            )
        }
    }
    /// Targets of the latest production release, or of the latest development
    /// release when there is no production release yet.
    pub fn targets(&self) -> Vec<String> {
        let mut targets: Vec<_> = self
            .latest("production")
            .or_else(|| self.latest("development"))
            .map(|r| {
                self.packages
                    .iter()
                    .filter(|p| r.package_ids.contains(&p.id))
                    .map(|p| p.target.clone())
                    .collect()
            })
            .unwrap_or_default();
        targets.sort();
        targets
    }
    pub fn view(&self, who: Option<&Identity>) -> Value {
        let targets = self.targets();
        let latest = self
            .latest("production")
            .or_else(|| self.latest("development"));
        // Who signed the current release's packages as author, by current ID.
        let mut signed_by: Vec<String> = latest
            .map(|r| {
                r.package_ids
                    .iter()
                    .filter_map(|id| self.packages.iter().find(|p| &p.id == id))
                    .filter_map(|p| p.author_signature.as_ref())
                    .map(|a| {
                        self.authors
                            .iter()
                            .find(|author| author.uuid == a.signer_uuid)
                            .map(|author| author.id.clone())
                            .unwrap_or_else(|| a.signer_id.clone())
                    })
                    .collect()
            })
            .unwrap_or_default();
        signed_by.sort();
        signed_by.dedup();
        let mut v = json!({"app_id":self.app_id,"name":self.name,"description":self.description,"tagline":self.tagline,"logo":self.logo,"banner":self.banner,"logo_alt":self.logo_alt,"banner_alt":self.banner_alt,"tags":self.tags,"visibility":self.visibility,"links":self.links,"interface_api_documentation_url":self.interface_api_documentation_url,"interface_use_cases":self.interface_use_cases,"interface_license":self.interface_license,"carousel":self.carousel,"published":self.published,"setup_step":self.setup_step,"created_at":self.created_at,"updated_at":self.updated_at,"authors":self.authors,"targets":targets,"unsupported_targets":latest.map(|r| r.unsupported_targets.clone()).unwrap_or_default(),"latest_production":self.latest("production"),"latest_development":self.latest("development"),"signed":latest.is_some_and(|r| r.package_ids.iter().all(|id| r.signatures.contains_key(id))),"signed_by_author":latest.is_some_and(|r| r.signed_by_author),"signed_by":signed_by,"withdrawn_releases":self.withdrawn(None),"rating":self.rating(),"review_count":self.reviews.len(),"installs":self.installs,"is_author":self.is_author(who),"is_admin":self.is_admin(who)});
        v["mcp"] = json!(self.mcp);
        v["silicon_friendly_level"] = json!(self.friendliness.level);
        if self.is_author(who) {
            v["friendliness_request"] = json!(self.friendliness.pending);
            v["organization_access"] = json!(self.organization_access);
            v["domains"] = json!(self.domains);
            v["user_storage"] = json!(self.user_storage);
            v["account_ids"] = json!(self.account_ids);
        }
        v["created_by"] = json!(
            self.history
                .iter()
                .find(|h| h.kind == "app.created")
                .map(|h| h.actor_uuid.as_str())
                .or_else(|| self.authors.first().map(|a| a.uuid.as_str()))
        );
        v["shared_with_me"] = json!(who.is_some_and(|w| {
            self.is_author(Some(w))
                && v["created_by"]
                    .as_str()
                    .is_some_and(|creator| creator != w.uuid)
        }));
        v["author_organizations"] = json!(self.author_organizations);
        v["organization_id"] = json!(self.organization_id);
        v["deleted_at"] = json!(self.deleted_at);
        v["restore_until"] = self
            .deleted_at
            .as_ref()
            .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
            .map(|at| json!((at + chrono::Duration::days(30)).to_rfc3339()))
            .unwrap_or(Value::Null);
        v["publisher"] = match &self.organization_id {
            Some(org) => {
                json!({"type":"organization","id":org,"name":self.organization_name,"logo_url":self.organization_logo_url})
            }
            None => json!({"type":"personal","uuid":self.admin_uuid}),
        };
        v["permissions"] = json!({"read":self.is_author(who),"edit":self.permits(who, silicon_publishing_policy::Permission::Edit),"publish":self.permits(who, silicon_publishing_policy::Permission::Publish),"manage":self.is_admin(who)});
        v
    }
    pub fn event(&mut self, who: &str, kind: &str, data: Value) {
        self.updated_at = now();
        self.history.push(History {
            id: new_id(),
            at: now(),
            actor_uuid: who.into(),
            kind: kind.into(),
            data,
            idempotency_key: None,
        });
    }
    pub fn readiness(&self) -> Value {
        let mut errors = vec![];
        if self.interface_documentation_required && self.interface_api_documentation_url.is_none() {
            errors.push(json!({"field":"interface_api_documentation_url","message":"Add an HTTPS link to your interface API documentation."}));
        }
        if self.name.trim().is_empty() {
            errors.push(json!({"field":"name","message":"App name is required."}));
        }
        if !(200..=600).contains(&self.description.chars().count()) {
            errors.push(json!({"field":"description","message":"Description must contain 200 to 600 characters."}));
        }
        // Apps published before taglines existed stay valid without one.
        if !self.published && self.tagline.is_empty() {
            errors.push(json!({"field":"tagline","message":format!("Tagline must contain 1 to {TAGLINE_MAX_CHARS} characters.")}));
        }
        if self.mcp.is_none() && self.releases.iter().all(Release::is_withdrawn) {
            errors.push(json!({"field":"packages","message":"Connect an HTTPS MCP server or create a development release with validated packages for linux-x86_64, windows-x86_64 and macos-aarch64, or a reason for each one it leaves out.","missing_targets":REQUIRED_RELEASE_TARGETS}));
        }
        for channel in ["development", "production"] {
            if let Some(release) = self.latest(channel) {
                let missing = uncovered_targets(
                    self.packages
                        .iter()
                        .filter(|p| release.package_ids.contains(&p.id))
                        .map(|p| p.target.as_str()),
                    &release.unsupported_targets,
                );
                if !missing.is_empty() {
                    errors.push(json!({"field":"packages","message":format!("The latest {channel} release is missing required targets without a reason: {}.", missing.join(", ")),"release_id":release.id,"channel":channel,"missing_targets":missing}));
                }
            }
        }
        let only_mcp = self.mcp.is_some() && self.releases.iter().all(Release::is_withdrawn);
        json!({"ready":errors.is_empty(),"errors":errors,
            "required_commands":if only_mcp { &[][..] } else { &COMMANDS[..] },
            "required_targets":if only_mcp { &[][..] } else { &REQUIRED_RELEASE_TARGETS[..] }})
    }
}
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Catalog {
    pub apps: BTreeMap<String, App>,
    pub invites: Vec<Invite>,
    pub reports: Vec<Value>,
    #[serde(default)]
    pub platforms: BTreeMap<String, Vec<String>>,
}
/// The longest tagline, in characters, that a store card shows on one line.
pub const TAGLINE_MAX_CHARS: usize = 60;
pub fn valid_app_id(s: &str) -> bool {
    (3..=30).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}
pub fn reserved_app_id(s: &str) -> bool {
    matches!(
        s,
        "accounts" | "silicon-accounts" | "developer" | "apps" | CATALOG_AUDIENCE
    )
}
pub fn version_tuple(s: &str) -> Option<(u64, u64, u64)> {
    let p: Vec<_> = s.split('.').collect();
    if p.len() != 3
        || p.iter().any(|p| {
            p.is_empty()
                || !p.bytes().all(|b| b.is_ascii_digit())
                || (p.len() > 1 && p.starts_with('0'))
        })
    {
        return None;
    }
    Some((p[0].parse().ok()?, p[1].parse().ok()?, p[2].parse().ok()?))
}

//! Every table and column of the old database. What is not in this list stops the move.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Text,
    Integer,
    Blob,
}
/// What the old server gave existing rows when it added a column later.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Later {
    Null,
    EmptyText,
}
#[derive(Debug)]
pub struct Column {
    pub name: &'static str,
    pub kind: Kind,
    /// Set when an older database may not have this column yet.
    pub later: Option<Later>,
}
#[derive(Debug)]
pub struct Table {
    pub name: &'static str,
    /// The first `key` columns are the primary key.
    pub columns: &'static [Column],
    pub key: usize,
    /// Whether the key may be printed. The others hold sign-ins, accounts or
    /// words that people chose, so only a SHA-256 of the key is shown.
    pub plain_key: bool,
}

const fn text(name: &'static str) -> Column {
    Column {
        name,
        kind: Kind::Text,
        later: None,
    }
}
const fn integer(name: &'static str) -> Column {
    Column {
        name,
        kind: Kind::Integer,
        later: None,
    }
}

/// Parents before children.
pub const TABLES: &[Table] = &[
    Table {
        name: "catalog",
        columns: &[integer("id"), text("document")],
        key: 1,
        plain_key: true,
    },
    Table {
        name: "idempotency",
        columns: &[
            text("actor"),
            text("key"),
            text("fingerprint"),
            text("response"),
            text("created_at"),
        ],
        key: 2,
        plain_key: false,
    },
    Table {
        name: "outbox",
        columns: &[
            text("id"),
            text("kind"),
            text("body"),
            text("created_at"),
            text("delivered_at"),
            integer("attempts"),
            text("last_error"),
        ],
        key: 1,
        plain_key: true,
    },
    Table {
        name: "pending_secrets",
        columns: &[
            text("actor"),
            text("key"),
            text("fingerprint"),
            text("app_id"),
            text("secret"),
            text("created_at"),
        ],
        key: 2,
        plain_key: false,
    },
    Table {
        name: "events",
        columns: &[
            integer("seq"),
            text("id"),
            text("type"),
            text("app_id"),
            text("actor_uuid"),
            text("visibility"),
            text("recipient_uuids"),
            text("recipient_emails"),
            text("data"),
            text("idempotency_key"),
            text("occurred_at"),
        ],
        key: 1,
        plain_key: true,
    },
    Table {
        name: "subscriptions",
        columns: &[
            text("id"),
            text("owner_uuid"),
            text("owner_id"),
            text("owner_emails"),
            text("app_id"),
            text("types"),
            text("channels"),
            text("delivery"),
            text("url"),
            text("secret"),
            text("status"),
            text("description"),
            integer("cursor"),
            text("created_at"),
            text("updated_at"),
            text("cancelled_at"),
        ],
        key: 1,
        plain_key: true,
    },
    Table {
        name: "subscription_deliveries",
        columns: &[
            text("id"),
            text("subscription_id"),
            integer("event_seq"),
            text("status"),
            integer("attempts"),
            integer("next_attempt_ms"),
            integer("created_ms"),
            text("created_at"),
            text("delivered_at"),
            text("last_attempt_at"),
            integer("last_status"),
            text("last_error"),
        ],
        key: 1,
        plain_key: true,
    },
    Table {
        name: "signing_keys",
        columns: &[
            text("key_id"),
            text("public_key"),
            text("first_seen_at"),
            text("endorsements"),
        ],
        key: 1,
        plain_key: true,
    },
    Table {
        name: "author_keys",
        columns: &[
            text("key_id"),
            text("owner_uuid"),
            text("owner_id"),
            text("name"),
            text("public_key"),
            text("created_at"),
            text("revoked_at"),
            text("revoked_reason"),
        ],
        key: 1,
        plain_key: true,
    },
    Table {
        name: "account_uuid_migrations",
        columns: &[
            text("old_uuid"),
            text("new_uuid"),
            text("kind"),
            text("migrated_at"),
        ],
        key: 1,
        plain_key: false,
    },
    Table {
        name: "event_identity_retirements",
        columns: &[integer("event_seq"), text("retired_at"), text("reason")],
        key: 1,
        plain_key: true,
    },
    Table {
        name: "app_user_storage",
        columns: &[
            text("app_id"),
            text("user_uuid"),
            text("values_json"),
            integer("revision"),
            text("updated_at"),
        ],
        key: 2,
        plain_key: false,
    },
    Table {
        name: "app_storage_replays",
        columns: &[
            text("actor"),
            text("key"),
            text("fingerprint"),
            text("response"),
            text("created_at"),
        ],
        key: 2,
        plain_key: false,
    },
    Table {
        name: "report_screenshots",
        columns: &[
            text("report_id"),
            text("key_hash"),
            text("name"),
            text("content_type"),
            Column {
                name: "data",
                kind: Kind::Blob,
                later: None,
            },
            text("created_at"),
        ],
        key: 1,
        plain_key: true,
    },
    Table {
        name: "sessions",
        columns: &[
            text("id"),
            text("access_token"),
            text("refresh_token"),
            integer("expires_at"),
            Column {
                name: "refresh_key",
                kind: Kind::Text,
                later: Some(Later::Null),
            },
        ],
        key: 1,
        plain_key: false,
    },
    Table {
        name: "oauth_pending",
        columns: &[
            text("state"),
            text("verifier"),
            text("return_to"),
            integer("expires_at"),
            Column {
                name: "origin",
                kind: Kind::Text,
                later: Some(Later::EmptyText),
            },
        ],
        key: 1,
        plain_key: false,
    },
    // Only there when the one-time command for app pages ran.
    Table {
        name: "catalog_presentation_updates",
        columns: &[text("revision"), text("applied_at")],
        key: 1,
        plain_key: true,
    },
];

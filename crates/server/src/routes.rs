//! Every public HTTP route, as `(method, path template)`.
//!
//! This table is the router's contract. The `` dispatcher refuses any
//! request whose method and path do not match an entry here before it reads
//! credentials or contacts another service, and `openapi.json` must describe
//! exactly these operations (a test compares them).

pub const ROUTES: &[(&str, &str)] = &[
    ("GET", "/health"),
    ("GET", "/openapi.json"),
    ("GET", "/.well-known/agent.json"),
    ("GET", "/.well-known/agent-card.json"),
    ("GET", "/.well-known/silicon-apps-keys.json"),
    ("GET", "/install.sh"),
    ("GET", "/install.ps1"),
    ("GET", "/capabilities"),
    ("GET", "/session"),
    ("GET", "/me"),
    ("GET", "/organizations"),
    ("GET", "/people"),
    ("GET", "/targets"),
    ("GET", "/apps"),
    ("POST", "/apps"),
    ("GET", "/apps/availability/{app_id}"),
    ("GET", "/apps/{app_id}"),
    ("PATCH", "/apps/{app_id}"),
    ("DELETE", "/apps/{app_id}"),
    ("POST", "/apps/{app_id}/restore"),
    ("GET", "/apps/{app_id}/storage-schema"),
    ("PUT", "/apps/{app_id}/storage-schema"),
    ("GET", "/apps/{app_id}/storage/users/{user_uuid}"),
    ("PATCH", "/apps/{app_id}/storage/users/{user_uuid}"),
    ("POST", "/apps/{app_id}/storage/users/{user_uuid}/reset"),
    ("PUT", "/apps/{app_id}/access"),
    ("GET", "/apps/{app_id}/organization-access"),
    ("PUT", "/apps/{app_id}/organization-access"),
    ("PUT", "/apps/{app_id}/mcp"),
    ("POST", "/apps/{app_id}/friendliness"),
    ("GET", "/friendliness"),
    ("PUT", "/friendliness/{app_id}"),
    ("GET", "/apps/{app_id}/readiness"),
    ("POST", "/apps/{app_id}/publish"),
    ("POST", "/apps/{app_id}/secret/rotate"),
    ("GET", "/apps/{app_id}/authors"),
    ("POST", "/apps/{app_id}/authors/leave"),
    ("DELETE", "/apps/{app_id}/authors/{uuid}"),
    ("POST", "/apps/{app_id}/admin"),
    ("DELETE", "/apps/{app_id}/organization-authors/{org_id}"),
    ("GET", "/apps/{app_id}/invites"),
    ("POST", "/apps/{app_id}/invites"),
    ("DELETE", "/apps/{app_id}/invites/{invite_id}"),
    ("GET", "/invites"),
    ("POST", "/invites/{invite_id}/accept"),
    ("POST", "/invites/{invite_id}/decline"),
    ("GET", "/apps/{app_id}/history"),
    ("GET", "/apps/{app_id}/packages"),
    ("POST", "/apps/{app_id}/packages/{target}"),
    ("GET", "/apps/{app_id}/packages/{package_id}/download"),
    ("GET", "/apps/{app_id}/releases"),
    ("POST", "/apps/{app_id}/releases"),
    ("POST", "/apps/{app_id}/releases/{release_id}/promote"),
    ("POST", "/apps/{app_id}/releases/{release_id}/withdraw"),
    ("GET", "/apps/{app_id}/resolve"),
    ("POST", "/updates"),
    ("POST", "/apps/{app_id}/installs"),
    ("GET", "/apps/{app_id}/reviews"),
    ("PUT", "/apps/{app_id}/review"),
    ("DELETE", "/apps/{app_id}/review"),
    ("GET", "/apps/{app_id}/webhook"),
    ("PUT", "/apps/{app_id}/webhook"),
    ("POST", "/apps/{app_id}/webhook/rotate"),
    ("POST", "/apps/{app_id}/media"),
    ("GET", "/apps/{app_id}/media/{media_id}"),
    ("GET", "/apps/{app_id}/events"),
    ("GET", "/apps/{app_id}/events/stream"),
    ("GET", "/authors/{uuid}"),
    ("GET", "/events"),
    ("GET", "/events/stream"),
    ("GET", "/subscriptions"),
    ("POST", "/subscriptions"),
    ("GET", "/subscriptions/{subscription_id}"),
    ("PATCH", "/subscriptions/{subscription_id}"),
    ("DELETE", "/subscriptions/{subscription_id}"),
    ("GET", "/subscriptions/{subscription_id}/deliveries"),
    ("POST", "/subscriptions/{subscription_id}/secret/rotate"),
    ("POST", "/subscriptions/{subscription_id}/ping"),
    ("GET", "/keys"),
    ("POST", "/keys"),
    ("DELETE", "/keys/{key_id}"),
    ("POST", "/platforms"),
    ("POST", "/reports"),
    ("GET", "/reports/{report_id}/screenshot"),
    ("GET", "/auth/login"),
    ("GET", "/auth/callback"),
    ("POST", "/auth/exchange"),
    ("POST", "/auth/refresh"),
    ("POST", "/auth/logout"),
];

/// The matching template for a concrete request path. Literal segments must be
/// equal; `{name}` matches one non-empty segment. Earlier entries win, so a
/// literal such as `availability` is chosen before an `{app_id}` placeholder.
pub fn find(method: &str, path: &str) -> Option<&'static str> {
    let segments: Vec<_> = path.trim_start_matches('/').split('/').collect();
    ROUTES
        .iter()
        .filter(|(m, _)| *m == method)
        .map(|(_, template)| *template)
        .find(|template| {
            let parts: Vec<_> = template.trim_start_matches('/').split('/').collect();
            parts.len() == segments.len()
                && parts.iter().zip(&segments).all(|(part, segment)| {
                    if part.starts_with('{') {
                        !segment.is_empty()
                    } else {
                        part == segment
                    }
                })
        })
}

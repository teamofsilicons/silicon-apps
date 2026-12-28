//! The store's pages read this API from the browser, at this address and with
//! the visitor's session cookie. Browsers show such an answer only to the site
//! it names, and it names the store's website and no other.

use crate::Shared;
use axum::{
    extract::{Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};

/// Around every answer of `/v1`, errors and refusals included. It decides only who
/// may read an answer. Who may change something is checked by `auth::check_csrf`.
pub async fn allow_store(State(s): State<Shared>, request: Request, next: Next) -> Response {
    if !request.uri().path().starts_with("/v1/") {
        return next.run(request).await;
    }
    let origin = request.headers().get(header::ORIGIN);
    let store = origin
        .filter(|origin| origin.as_bytes() == s.config.pages_origin().as_bytes())
        .cloned();
    let question = request.method() == Method::OPTIONS
        && request
            .headers()
            .contains_key(header::ACCESS_CONTROL_REQUEST_METHOD);
    let mut response = if store.is_some() && question {
        // The pages only read, and with no headers of their own.
        let rules = [
            (header::ACCESS_CONTROL_ALLOW_METHODS, "GET"),
            (header::ACCESS_CONTROL_MAX_AGE, "7200"),
        ];
        (StatusCode::NO_CONTENT, rules).into_response()
    } else {
        next.run(request).await
    };
    let headers = response.headers_mut();
    if let Some(store) = store {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, store);
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
            HeaderValue::from_static("true"),
        );
    }
    let varies = headers.get_all(header::VARY).iter().any(|value| {
        value.to_str().is_ok_and(|value| {
            value
                .split(',')
                .any(|name| name.trim().eq_ignore_ascii_case("origin"))
        })
    });
    if !varies {
        headers.append(header::VARY, HeaderValue::from_static("Origin"));
    }
    response
}

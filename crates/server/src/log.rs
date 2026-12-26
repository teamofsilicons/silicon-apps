//! What the server says while it runs: one JSON object per line on the output.
//! Never put tokens, secrets, addresses of the database or private content in it.
use serde_json::{Value, json};

fn line(level: &str, message: &str, fields: Value) {
    let mut line = json!({"time":crate::model::now(),"level":level,"message":message});
    if let (Some(line), Value::Object(fields)) = (line.as_object_mut(), fields) {
        line.extend(fields);
    }
    println!("{line}");
}
pub fn info(message: &str, fields: Value) {
    line("info", message, fields);
}
pub fn error(message: &str, fields: Value) {
    line("error", message, fields);
}

/// What went wrong with the database, without its address or any saved value.
pub fn database(error: &sqlx::Error) -> String {
    match error {
        sqlx::Error::Database(e) => format!(
            "SQLSTATE {}{}",
            e.code().unwrap_or_default(),
            e.constraint()
                .map(|name| format!(" ({name})"))
                .unwrap_or_default()
        ),
        sqlx::Error::Io(e) => format!("connection: {:?}", e.kind()),
        sqlx::Error::PoolTimedOut => "no free connection".into(),
        sqlx::Error::PoolClosed => "closed".into(),
        sqlx::Error::Tls(_) => "TLS failed".into(),
        sqlx::Error::Configuration(_) => "DATABASE_URL is not usable".into(),
        sqlx::Error::RowNotFound => "a row is missing".into(),
        _ => "unexpected answer".into(),
    }
}

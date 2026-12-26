//! One value of one row, the same on both sides, and the checksum over them.

use crate::tables::Table;
use sha2::{Digest as _, Sha256};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Value {
    Null,
    Integer(i64),
    Text(String),
    Blob(Vec<u8>),
}
impl Value {
    pub fn len(&self) -> usize {
        match self {
            Self::Null => 1,
            Self::Integer(_) => 8,
            Self::Text(v) => v.len(),
            Self::Blob(v) => v.len(),
        }
    }
}

/// A SHA-256 over values. Every value goes in with its kind and its length, so
/// two different rows can never give the same bytes.
pub struct Checksum(Sha256);
impl Checksum {
    pub fn new(name: &str) -> Self {
        let mut sum = Self(Sha256::new());
        sum.part(b't', name.as_bytes());
        sum
    }
    fn part(&mut self, kind: u8, bytes: &[u8]) {
        self.0.update([kind]);
        self.0.update((bytes.len() as u64).to_be_bytes());
        self.0.update(bytes);
    }
    pub fn row(&mut self, values: &[Value]) {
        self.0.update([b'r']);
        self.0.update((values.len() as u64).to_be_bytes());
        for value in values {
            match value {
                Value::Null => self.part(b'0', &[]),
                Value::Integer(v) => self.part(b'i', &v.to_be_bytes()),
                Value::Text(v) => self.part(b's', v.as_bytes()),
                Value::Blob(v) => self.part(b'b', v),
            }
        }
    }
    pub fn finish(self) -> String {
        hex::encode(self.0.finalize())
    }
}

/// Names one row without showing anything private. `place` counts from 1 in key order.
pub fn row_name(table: &Table, key: &[Value], place: u64) -> String {
    if table.plain_key {
        let parts: Vec<_> = table
            .columns
            .iter()
            .zip(key)
            .map(|(column, value)| match value {
                Value::Integer(v) => format!("{}={v}", column.name),
                Value::Text(v) => {
                    let short: String = v.chars().take(80).collect();
                    format!("{}={short:?}", column.name)
                }
                Value::Null => format!("{}=NULL", column.name),
                Value::Blob(_) => format!("{}=?", column.name),
            })
            .collect();
        return format!("table {}, row {}", table.name, parts.join(", "));
    }
    let mut sum = Sha256::new();
    for value in key {
        if let Value::Text(v) = value {
            sum.update(v.as_bytes());
        }
        sum.update([0]);
    }
    format!(
        "table {}, row number {place} in key order (SHA-256 of its key {})",
        table.name,
        &hex::encode(sum.finalize())[..12]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sum(rows: &[&[Value]]) -> String {
        let mut sum = Checksum::new("x");
        for row in rows {
            sum.row(row);
        }
        sum.finish()
    }
    #[test]
    fn different_rows_never_share_a_checksum() {
        let t = |v: &str| Value::Text(v.into());
        let all = [
            sum(&[]),
            sum(&[&[]]),
            sum(&[&[Value::Null]]),
            sum(&[&[t("")]]),
            sum(&[&[Value::Blob(vec![])]]),
            sum(&[&[t("ab"), t("c")]]),
            sum(&[&[t("a"), t("bc")]]),
            sum(&[&[t("abc")]]),
            sum(&[&[t("ab")], &[t("c")]]),
            sum(&[&[Value::Integer(1)]]),
            sum(&[&[t("1")]]),
            sum(&[&[Value::Null, t("")]]),
            sum(&[&[t(""), Value::Null]]),
        ];
        let different: std::collections::BTreeSet<_> = all.iter().collect();
        assert_eq!(different.len(), all.len());
    }
    #[test]
    fn private_keys_are_not_printed() {
        let table = |name| {
            crate::tables::TABLES
                .iter()
                .find(|t| t.name == name)
                .unwrap()
        };
        let name = row_name(table("sessions"), &[Value::Text("secret-cookie".into())], 7);
        assert!(!name.contains("secret-cookie") && name.contains("row number 7"));
        let name = row_name(table("events"), &[Value::Integer(9)], 7);
        assert_eq!(name, "table events, row seq=9");
    }
}

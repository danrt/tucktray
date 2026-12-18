use serde::{Serialize, Serializer};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("encryption error: {0}")]
    Crypto(String),
    #[error("clipboard error: {0}")]
    Clipboard(String),
    #[error("{0}")]
    Invalid(String),
    #[error("item {0} not found")]
    NotFound(i64),
    #[error("{0}")]
    Update(String),
}

pub type Result<T> = std::result::Result<T, Error>;

// Commands return errors to the UI as plain strings.
impl Serialize for Error {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

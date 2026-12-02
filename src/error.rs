use std::fmt;

/// Recoverable failure. Messages are safe to print: secrets are scrubbed
/// before they are stored here.
#[derive(Debug)]
pub enum Error {
    Db(String),
    Http(String),
    Parse(String),
    NotFound(String),
    Invalid(String),
    Io(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Db(m) => write!(f, "database: {m}"),
            Error::Http(m) => write!(f, "http: {m}"),
            Error::Parse(m) => write!(f, "parse: {m}"),
            Error::NotFound(m) => write!(f, "not found: {m}"),
            Error::Invalid(m) => write!(f, "{m}"),
            Error::Io(m) => write!(f, "io: {m}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<rusqlite::Error> for Error {
    fn from(value: rusqlite::Error) -> Self {
        Error::Db(value.to_string())
    }
}

impl From<serde_json::Error> for Error {
    fn from(value: serde_json::Error) -> Self {
        Error::Parse(value.to_string())
    }
}

impl From<std::io::Error> for Error {
    fn from(value: std::io::Error) -> Self {
        Error::Io(value.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

pub fn status_code(err: &Error) -> u16 {
    match err {
        Error::Invalid(_) => 400,
        Error::NotFound(_) => 404,
        Error::Http(_) | Error::Parse(_) => 502,
        Error::Db(_) | Error::Io(_) => 500,
    }
}

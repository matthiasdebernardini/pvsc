//! The library's one error type. Each error knows its machine code and the
//! fix an agent should try, so the CLI only copies them into its envelope.

use std::fmt;

/// Every way a library call can fail.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The graph engine refused or failed a statement.
    Relate(relate::Error),
    /// A file could not be read or written.
    Io(std::io::Error),
    /// A CSV file did not parse.
    Csv(String),
    /// An HTTP call failed (network, status, or a reply that did not parse).
    Http(String),
    /// A named thing does not exist in the graph.
    NotFound { kind: &'static str, name: String },
    /// An argument has a value the library cannot use.
    Invalid { message: String, fix: String },
}

/// The library's result: `Ok`, or one [`Error`].
pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// An argument the library cannot use: what is wrong, and the fix to try.
    // The call sites pass a mix of literals and `format!` strings; `impl Into`
    // keeps each one free of `.into()` (the guide's call-site ergonomics exception).
    // ast-grep-ignore: impl-into-param
    pub fn invalid(message: impl Into<String>, fix: impl Into<String>) -> Self {
        Error::Invalid {
            message: message.into(),
            fix: fix.into(),
        }
    }

    /// A `kind` of thing (an ingredient, a lot, a meal) named `name` is not in the graph.
    // Same call-site ergonomics as `invalid`: callers pass `&str` and `String` names.
    // ast-grep-ignore: impl-into-param
    pub fn not_found(kind: &'static str, name: impl Into<String>) -> Self {
        Error::NotFound {
            kind,
            name: name.into(),
        }
    }

    /// The machine-readable code for this error.
    pub fn code(&self) -> String {
        match self {
            Error::Relate(relate::Error::Locked(_)) => "STORE_LOCKED".into(),
            Error::Relate(_) => "STORE_ERROR".into(),
            Error::Io(_) => "IO_ERROR".into(),
            Error::Csv(_) => "CSV_ERROR".into(),
            Error::Http(_) => "HTTP_ERROR".into(),
            Error::NotFound { kind, .. } => format!("{}_NOT_FOUND", kind.to_uppercase()),
            Error::Invalid { .. } => "INVALID_INPUT".into(),
        }
    }

    /// What the caller should do about it.
    pub fn fix(&self) -> String {
        match self {
            Error::Relate(relate::Error::Locked(_)) => {
                "Another process holds the store. Wait for it to finish, then retry.".into()
            }
            Error::Relate(_) => "Check the store path with --db; if the store is damaged, restore it from git.".into(),
            Error::Io(_) => "Check that the file exists and the directory is writable.".into(),
            Error::Csv(_) => "Fix the named row and column in the CSV file.".into(),
            Error::Http(_) => "Check the network and retry; a rerun resumes where it stopped.".into(),
            Error::NotFound { kind, .. } => match *kind {
                "ingredient" => "List the catalogue with `pvsc catalog` and use an exact name.".into(),
                "lot" => "List the kitchen with `pvsc kitchen` and use a lot id from it.".into(),
                "trip" => "Use a trip id from the `trip` column of `pvsc kitchen`, or leave out --trip.".into(),
                "meal" => "Nothing in stock fills a PCSV slot: add lots with `pvsc kitchen add`.".into(),
                "dish" => "List the dishes with `pvsc dishes` and use an exact name; load them with `pvsc catalog load`.".into(),
                "plan" => "List the planned meals with `pvsc plan` and use a meal id from it.".into(),
                "store" => "Build it with `pvsc demo` or load the catalogue with `pvsc catalog load`.".into(),
                "eaten" =>"Rate a meal that was eaten: `pvsc likes` lists the latest unrated ones, and `pvsc ate` answers each id.".into(),
                _ => format!("Check the {kind} name."),
            },
            Error::Invalid { fix, .. } => fix.clone(),
        }
    }

    /// Whether the same call may succeed later.
    pub fn retryable(&self) -> bool {
        matches!(
            self,
            Error::Relate(relate::Error::Locked(_)) | Error::Http(_)
        )
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Relate(e) => write!(f, "graph store: {e}"),
            Error::Io(e) => write!(f, "file: {e}"),
            Error::Csv(m) => write!(f, "csv: {m}"),
            Error::Http(m) => write!(f, "http: {m}"),
            Error::NotFound { kind, name } => write!(f, "no {kind} found: {name}"),
            Error::Invalid { message, .. } => f.write_str(message),
        }
    }
}

impl std::error::Error for Error {}

impl From<relate::Error> for Error {
    fn from(e: relate::Error) -> Self {
        Error::Relate(e)
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

//! iOS stand-in for the `keyring` calls rustudio-account makes. Secrets live in
//! files under the app's sandbox (Library/Application Support/rustudio/keyring,
//! mode 0600; iOS encrypts the container at rest).
use std::fmt;
use std::path::PathBuf;

#[derive(Debug)]
pub enum Error {
    NoEntry,
    PlatformFailure(String),
    BadEncoding(Vec<u8>),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NoEntry => write!(f, "no matching entry found"),
            Error::PlatformFailure(e) => write!(f, "platform failure: {e}"),
            Error::BadEncoding(_) => write!(f, "stored secret is not valid UTF-8"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

pub struct Entry(PathBuf);

fn name(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect()
}

impl Entry {
    pub fn new(service: &str, user: &str) -> Result<Self> {
        let home = std::env::var_os("HOME").ok_or_else(|| Error::PlatformFailure("HOME is not set".into()))?;
        let dir = PathBuf::from(home).join("Library/Application Support/rustudio/keyring");
        std::fs::create_dir_all(&dir).map_err(|e| Error::PlatformFailure(e.to_string()))?;
        Ok(Self(dir.join(format!("{}__{}", name(service), name(user)))))
    }

    pub fn get_secret(&self) -> Result<Vec<u8>> {
        match std::fs::read(&self.0) {
            Ok(b) => Ok(b),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(Error::NoEntry),
            Err(e) => Err(Error::PlatformFailure(e.to_string())),
        }
    }

    pub fn set_secret(&self, secret: &[u8]) -> Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&self.0)
            .map_err(|e| Error::PlatformFailure(e.to_string()))?;
        f.write_all(secret).map_err(|e| Error::PlatformFailure(e.to_string()))
    }

    pub fn get_password(&self) -> Result<String> {
        String::from_utf8(self.get_secret()?).map_err(|e| Error::BadEncoding(e.into_bytes()))
    }

    pub fn set_password(&self, password: &str) -> Result<()> {
        self.set_secret(password.as_bytes())
    }

    pub fn delete_credential(&self) -> Result<()> {
        match std::fs::remove_file(&self.0) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(Error::NoEntry),
            Err(e) => Err(Error::PlatformFailure(e.to_string())),
        }
    }
}

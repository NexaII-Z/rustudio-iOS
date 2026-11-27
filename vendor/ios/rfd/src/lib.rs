//! iOS stand-in for the parts of rfd 0.15 rustudio calls. Every dialog resolves to
//! "cancelled" (None); files come in through the app's Documents folder
//! (Files app > On My iPhone > rustudio).
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct FileHandle(PathBuf);

impl FileHandle {
    pub fn path(&self) -> &Path {
        &self.0
    }
}

#[derive(Default)]
pub struct AsyncFileDialog;

impl AsyncFileDialog {
    pub fn new() -> Self {
        Self
    }
    pub fn set_title(self, _title: impl Into<String>) -> Self {
        self
    }
    pub fn add_filter(self, _name: impl Into<String>, _extensions: &[impl ToString]) -> Self {
        self
    }
    pub fn set_file_name(self, _name: impl Into<String>) -> Self {
        self
    }
    pub fn set_directory<P: AsRef<Path>>(self, _path: P) -> Self {
        self
    }
    pub async fn pick_file(self) -> Option<FileHandle> {
        None
    }
    pub async fn pick_files(self) -> Option<Vec<FileHandle>> {
        None
    }
    pub async fn pick_folder(self) -> Option<FileHandle> {
        None
    }
    pub async fn save_file(self) -> Option<FileHandle> {
        None
    }
}

//! Errors and warnings with the file, line and column they came from.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Warning,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub severity: Severity,
    /// The file as the library names it (its path inside the folder).
    pub file: String,
    pub line: u32,
    pub column: u32,
    pub message: String,
}

impl std::fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = match self.severity {
            Severity::Warning => "warning",
            Severity::Error => "error",
        };
        write!(f, "{}({}, {}): {kind}: {}", self.file, self.line, self.column, self.message)
    }
}

/// A place in the source; `file` indexes [`Log::files`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Location {
    pub file: u32,
    pub line: u32,
    pub column: u32,
}

/// At most this many messages are kept per effect.
const MAX_MESSAGES: usize = 200;

#[derive(Default)]
pub(crate) struct Log {
    pub files: Vec<String>,
    pub messages: Vec<Diagnostic>,
    pub errors: usize,
}

impl Log {
    pub fn file(&mut self, name: &str) -> u32 {
        match self.files.iter().position(|f| f == name) {
            Some(i) => i as u32,
            // (an effect that names thousands of files in #line)
            None if self.files.len() >= 4096 => 0,
            None => {
                self.files.push(name.to_owned());
                self.files.len() as u32 - 1
            }
        }
    }

    pub fn name(&self, file: u32) -> &str {
        self.files.get(file as usize).map_or("", String::as_str)
    }

    fn push(&mut self, severity: Severity, at: Location, message: String) {
        // (the first errors matter; the rest usually follow from them)
        if self.messages.len() < MAX_MESSAGES {
            let file = self.name(at.file).to_owned();
            self.messages.push(Diagnostic { severity, file, line: at.line, column: at.column, message });
        }
    }

    pub fn error(&mut self, at: Location, message: impl Into<String>) {
        self.errors += 1;
        self.push(Severity::Error, at, message.into());
    }

    pub fn warning(&mut self, at: Location, message: impl Into<String>) {
        self.push(Severity::Warning, at, message.into());
    }
}

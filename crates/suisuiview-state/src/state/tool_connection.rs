//! Connection files: how to run an image tool that was not written for
//! SuiSuiView.
//!
//! The whole contract is "a folder of images in, images of the same name out",
//! so a connection is only a program name and its arguments. The user adds the
//! file, installs the tool and chooses its program; SuiSuiView ships neither.
//! A connection may come from a stranger, so it is checked before it is kept,
//! never names a path, and stays off until the user has seen its command.

use super::AppSettings;
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::path::Path;
use suisuiview_source::plugin::manifest::LocalizedText;

/// The connection file version this build reads.
const VERSION: u64 = 1;
const INPUT: &str = "{in}";
const OUTPUT: &str = "{out}";
/// Far above any real file; a larger one is not a connection.
pub const MAX_CONNECTION_FILE_BYTES: u64 = 64 * 1024;
const MAX_SHORT_TEXT: usize = 60;
const MAX_LONG_TEXT: usize = 600;
const MAX_ARGUMENTS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolKind {
    /// Returns the same picture with more pixels.
    Upscale,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolConnection {
    connection: u64,
    pub id: String,
    pub name: String,
    /// What the tool does, in the author's words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<LocalizedText>,
    pub kind: ToolKind,
    /// Where the user gets the tool.
    pub homepage: String,
    /// File name of the program, shown while the user looks for it.
    pub program: String,
    run: Vec<String>,
    /// The tool sends pages to a server.
    pub network: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolConnectionError {
    NotJson(String),
    /// Some other JSON file.
    NotAConnection,
    /// Written for a newer SuiSuiView.
    NewerVersion,
    Invalid(String),
}

/// What adding a connection did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolConnectionChange {
    Added,
    Replaced,
    Unchanged,
}

impl ToolConnection {
    pub fn parse(bytes: &[u8]) -> Result<Self, ToolConnectionError> {
        // Text editors may save a hand-written file with a UTF-8 BOM.
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        let document: serde_json::Value = serde_json::from_slice(bytes)
            .map_err(|error| ToolConnectionError::NotJson(error.to_string()))?;
        match document.get("connection").map(serde_json::Value::as_u64) {
            None => return Err(ToolConnectionError::NotAConnection),
            Some(Some(version)) if version > VERSION => {
                return Err(ToolConnectionError::NewerVersion)
            }
            Some(_) => {}
        }
        let connection: Self = serde_json::from_value(document)
            .map_err(|error| ToolConnectionError::Invalid(error.to_string()))?;
        connection
            .validate()
            .map_err(ToolConnectionError::Invalid)?;
        Ok(connection)
    }

    fn validate(&self) -> Result<(), String> {
        if self.connection != VERSION {
            return Err(format!("connection must be {VERSION}"));
        }
        let id_ok = !self.id.is_empty()
            && self.id.len() <= MAX_SHORT_TEXT
            && self
                .id
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
        if !id_ok {
            return Err("id must use a-z, 0-9 and -".to_owned());
        }
        check_text("name", &self.name, MAX_SHORT_TEXT)?;
        check_text("program", &self.program, MAX_SHORT_TEXT)?;
        if self.program.contains(['/', '\\', ':']) {
            return Err("program must be a file name, not a path".to_owned());
        }
        match &self.description {
            None => {}
            Some(LocalizedText::Plain(text)) => check_text("description", text, MAX_LONG_TEXT)?,
            Some(LocalizedText::Localized(texts)) => {
                for text in texts.values() {
                    check_text("description", text, MAX_LONG_TEXT)?;
                }
            }
        }
        check_text("homepage", &self.homepage, MAX_LONG_TEXT)?;
        if !self.homepage.starts_with("https://") || self.homepage.contains(char::is_whitespace) {
            return Err("homepage must be an https address".to_owned());
        }
        if self.run.len() > MAX_ARGUMENTS {
            return Err(format!("run has more than {MAX_ARGUMENTS} entries"));
        }
        for argument in &self.run {
            check_text("run", argument, MAX_LONG_TEXT)?;
        }
        for placeholder in [INPUT, OUTPUT] {
            if !self
                .run
                .iter()
                .any(|argument| argument.contains(placeholder))
            {
                return Err(format!("run must contain {placeholder}"));
            }
        }
        Ok(())
    }

    /// The program's arguments for one run. Each entry stays one argument, so
    /// a folder name can never turn into another option.
    pub fn arguments(&self, input: &Path, output: &Path) -> Vec<OsString> {
        self.run
            .iter()
            .map(|argument| {
                let mut built = OsString::new();
                let mut rest = argument.as_str();
                while let Some((at, placeholder)) = [INPUT, OUTPUT]
                    .into_iter()
                    .filter_map(|placeholder| rest.find(placeholder).map(|at| (at, placeholder)))
                    .min()
                {
                    built.push(&rest[..at]);
                    built.push(if placeholder == INPUT { input } else { output });
                    rest = &rest[at + placeholder.len()..];
                }
                built.push(rest);
                built
            })
            .collect()
    }

    /// The command as the user sees it before turning the tool on. Quotes show
    /// where an argument with spaces begins and ends.
    pub fn command_text(&self) -> String {
        std::iter::once(&self.program)
            .chain(&self.run)
            .map(|part| {
                if part.contains(' ') {
                    format!("\"{part}\"")
                } else {
                    part.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Texts come from the file's author and are shown next to the command, so
/// nothing invisible or direction-changing may hide in them.
fn check_text(field: &str, text: &str, max_chars: usize) -> Result<(), String> {
    let hidden = |character: char| {
        character.is_control()
            || matches!(
                character,
                '\u{200B}'..='\u{200F}'
                    | '\u{2028}'..='\u{202E}'
                    | '\u{2060}'..='\u{206F}'
                    | '\u{FEFF}'
            )
    };
    if text.trim().is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    if text.chars().count() > max_chars {
        return Err(format!("{field} is longer than {max_chars} characters"));
    }
    if text.contains(hidden) {
        return Err(format!("{field} contains invisible characters"));
    }
    Ok(())
}

impl AppSettings {
    /// Adds a connection, or replaces the one with the same id. It starts
    /// turned off either way: the user has not seen its command yet. A program
    /// chosen earlier for this id is kept.
    pub fn add_tool_connection(&mut self, connection: ToolConnection) -> ToolConnectionChange {
        let known = self.tool_connections.get(&connection.id);
        if known == Some(&connection) {
            return ToolConnectionChange::Unchanged;
        }
        let change = if known.is_some() {
            ToolConnectionChange::Replaced
        } else {
            ToolConnectionChange::Added
        };
        if self.upscale_tool == connection.id {
            self.upscale_tool.clear();
        }
        self.tool_connections
            .insert(connection.id.clone(), connection);
        change
    }

    pub fn remove_tool_connection(&mut self, id: &str) {
        self.tool_connections.remove(id);
        self.tool_programs.remove(id);
        if self.upscale_tool == id {
            self.upscale_tool.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn document() -> serde_json::Value {
        json!({
            "connection": 1,
            "id": "sample",
            "name": "Sample",
            "description": { "en": "Enlarges pages.", "ko": "페이지를 확대합니다." },
            "kind": "upscale",
            "homepage": "https://example.com/sample",
            "program": "sample.exe",
            "run": ["{in}", "-o", "{out}"],
            "network": false
        })
    }

    fn parse(document: &serde_json::Value) -> Result<ToolConnection, ToolConnectionError> {
        ToolConnection::parse(document.to_string().as_bytes())
    }

    fn with(key: &str, value: serde_json::Value) -> Result<ToolConnection, ToolConnectionError> {
        let mut document = document();
        document[key] = value;
        parse(&document)
    }

    #[test]
    fn a_file_with_a_bom_or_without_a_description_is_read() {
        let mut bytes = b"\xEF\xBB\xBF".to_vec();
        bytes.extend_from_slice(document().to_string().as_bytes());
        assert!(ToolConnection::parse(&bytes).is_ok());
        let mut plain = document();
        plain.as_object_mut().unwrap().remove("description");
        assert_eq!(parse(&plain).unwrap().description, None);
        assert!(with("description", json!("Enlarges pages.")).is_ok());
    }

    #[test]
    fn other_files_and_newer_ones_are_told_apart() {
        use ToolConnectionError as E;
        assert!(matches!(ToolConnection::parse(b"{ no"), Err(E::NotJson(_))));
        assert_eq!(parse(&json!({"id": "x"})), Err(E::NotAConnection));
        assert_eq!(parse(&json!([1, 2])), Err(E::NotAConnection));
        assert_eq!(with("connection", json!(2)), Err(E::NewerVersion));
        assert!(matches!(with("connection", json!("1")), Err(E::Invalid(_))));
        assert!(matches!(with("kind", json!("paint")), Err(E::Invalid(_))));
    }

    #[test]
    fn a_misleading_connection_is_refused() {
        for (key, value) in [
            ("id", json!("Sample Tool")),
            ("name", json!(" ")),
            ("name", json!("x".repeat(61))),
            ("name", json!("safe\u{202E}exe.tool")),
            ("program", json!("C:\\Windows\\sample.exe")),
            ("program", json!("../sample.exe")),
            ("homepage", json!("http://example.com")),
            ("homepage", json!("https://example.com/ file:///c:/")),
            ("run", json!(["{in}"])),
            ("run", json!(["{out}"])),
            ("run", json!(["{in}", "{out}", "\n--hidden"])),
            ("run", json!(vec!["{in}{out}"; 65])),
            ("description", json!({ "en": "a\u{200B}b" })),
        ] {
            assert!(
                matches!(
                    with(key, value.clone()),
                    Err(ToolConnectionError::Invalid(_))
                ),
                "{key}: {value}"
            );
        }
    }

    #[test]
    fn arguments_keep_folder_names_in_one_piece() {
        let connection = with("run", json!(["--from={in}", "-o", "{out}", "a b"])).unwrap();
        let arguments = connection.arguments(Path::new("C:/a b/in"), Path::new("C:/a b/out"));
        assert_eq!(arguments, ["--from=C:/a b/in", "-o", "C:/a b/out", "a b"]);
        assert_eq!(
            connection.command_text(),
            "sample.exe --from={in} -o {out} \"a b\""
        );
    }

    #[test]
    fn a_new_command_never_starts_turned_on() {
        let mut settings = AppSettings {
            upscale_tool: "sample".to_owned(),
            ..AppSettings::default()
        };
        let first = parse(&document()).unwrap();
        assert_eq!(
            settings.add_tool_connection(first.clone()),
            ToolConnectionChange::Added
        );
        assert!(settings.upscale_tool.is_empty());

        settings
            .tool_programs
            .insert("sample".to_owned(), "C:/sample.exe".to_owned());
        settings.upscale_tool = "sample".to_owned();
        assert_eq!(
            settings.add_tool_connection(first),
            ToolConnectionChange::Unchanged
        );
        assert_eq!(settings.upscale_tool, "sample");

        let other = with("run", json!(["{in}", "{out}", "--other"])).unwrap();
        assert_eq!(
            settings.add_tool_connection(other),
            ToolConnectionChange::Replaced
        );
        assert!(settings.upscale_tool.is_empty());
        assert_eq!(settings.tool_programs["sample"], "C:/sample.exe");

        settings.upscale_tool = "sample".to_owned();
        settings.remove_tool_connection("sample");
        assert_eq!(settings, AppSettings::default());
    }
}

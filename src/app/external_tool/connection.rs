//! Connection files: how to run a tool that was not written for SuiSuiView.
//!
//! The whole contract is "a folder of images in, images of the same name out",
//! so a connection is only a program name and its arguments. The user installs
//! the tool; SuiSuiView never downloads one.

use serde::Deserialize;
use std::ffi::OsString;
use std::path::Path;
use std::sync::LazyLock;

/// The connection file version this build reads.
const VERSION: u32 = 1;
const INPUT: &str = "{in}";
const OUTPUT: &str = "{out}";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(in crate::app) enum ToolKind {
    /// Returns the same picture with more pixels.
    Upscale,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(in crate::app) struct Connection {
    connection: u32,
    pub(in crate::app) id: String,
    pub(in crate::app) name: String,
    pub(in crate::app) kind: ToolKind,
    pub(in crate::app) homepage: String,
    /// File name of the program, shown while the user looks for it.
    pub(in crate::app) program: String,
    run: Vec<String>,
    /// The tool sends pages to a server.
    pub(in crate::app) network: bool,
}

impl Connection {
    pub(in crate::app) fn parse(text: &str) -> Result<Self, String> {
        let connection: Self = serde_json::from_str(text).map_err(|error| error.to_string())?;
        connection.validate()?;
        Ok(connection)
    }

    fn validate(&self) -> Result<(), String> {
        if self.connection != VERSION {
            return Err(format!(
                "connection version {} is not known",
                self.connection
            ));
        }
        let id_ok = !self.id.is_empty()
            && self
                .id
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
        if !id_ok {
            return Err("id must use a-z, 0-9 and -".to_owned());
        }
        if self.name.trim().is_empty() || self.program.trim().is_empty() {
            return Err("name and program must not be empty".to_owned());
        }
        if !self.homepage.starts_with("https://") {
            return Err("homepage must be an https address".to_owned());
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
    pub(in crate::app) fn arguments(&self, input: &Path, output: &Path) -> Vec<OsString> {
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

    /// The command as the user sees it before turning the tool on.
    pub(in crate::app) fn command_text(&self) -> String {
        std::iter::once(self.program.as_str())
            .chain(self.run.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// The connections that ship with SuiSuiView.
pub(in crate::app) fn built_in() -> &'static [Connection] {
    static BUILT_IN: LazyLock<Vec<Connection>> = LazyLock::new(|| {
        [include_str!("mangajanai.json")]
            .into_iter()
            .filter_map(|text| Connection::parse(text).ok())
            .collect()
    });
    &BUILT_IN
}

pub(in crate::app) fn find(id: &str) -> Option<&'static Connection> {
    built_in().iter().find(|connection| connection.id == id)
}

//! Adding a connection file: from the button in the settings or by dropping it
//! on the window.

use crate::core::i18n::I18n;
use crate::core::state::{
    AppSettings, ToolConnection, ToolConnectionChange, ToolConnectionError,
    MAX_CONNECTION_FILE_BYTES,
};
use std::io::Read;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::app) enum ConnectionFileError {
    Unreadable(String),
    Refused(ToolConnectionError),
}

impl ConnectionFileError {
    /// Nothing in the file says it was meant as a connection.
    pub(in crate::app) fn is_some_other_file(&self) -> bool {
        matches!(
            self,
            Self::Unreadable(_)
                | Self::Refused(
                    ToolConnectionError::NotJson(_) | ToolConnectionError::NotAConnection
                )
        )
    }

    fn text(&self, i18n: I18n) -> String {
        let with_error =
            |key: &str, error: &String| i18n.with_vars(key, &[("error", error.clone())]);
        match self {
            Self::Unreadable(error) => with_error("tool.connection.unreadable", error),
            Self::Refused(ToolConnectionError::NotJson(error)) => {
                with_error("tool.connection.not_json", error)
            }
            Self::Refused(ToolConnectionError::NotAConnection) => {
                i18n.text("tool.connection.not_connection")
            }
            Self::Refused(ToolConnectionError::NewerVersion) => i18n.text("tool.connection.newer"),
            Self::Refused(ToolConnectionError::Invalid(error)) => {
                with_error("tool.connection.invalid", error)
            }
        }
    }
}

pub(in crate::app) fn read(path: &Path) -> Result<ToolConnection, ConnectionFileError> {
    let unreadable = |error: std::io::Error| ConnectionFileError::Unreadable(error.to_string());
    let file = std::fs::File::open(path).map_err(unreadable)?;
    let mut bytes = Vec::new();
    file.take(MAX_CONNECTION_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(unreadable)?;
    if bytes.len() as u64 > MAX_CONNECTION_FILE_BYTES {
        return Err(ConnectionFileError::Refused(
            ToolConnectionError::NotAConnection,
        ));
    }
    ToolConnection::parse(&bytes).map_err(ConnectionFileError::Refused)
}

/// Adds what `read` returned to `settings`. Returns whether they changed and
/// what to tell the user.
pub(in crate::app) fn add(
    settings: &mut AppSettings,
    read: Result<ToolConnection, ConnectionFileError>,
    i18n: I18n,
) -> (bool, String) {
    let connection = match read {
        Ok(connection) => connection,
        Err(error) => return (false, error.text(i18n)),
    };
    let name = connection.name.clone();
    let change = settings.add_tool_connection(connection);
    let key = match change {
        ToolConnectionChange::Added => "settings.tools.added",
        ToolConnectionChange::Replaced => "settings.tools.replaced",
        ToolConnectionChange::Unchanged => "settings.tools.unchanged",
    };
    (
        change != ToolConnectionChange::Unchanged,
        i18n.with_vars(key, &[("tool", name)]),
    )
}

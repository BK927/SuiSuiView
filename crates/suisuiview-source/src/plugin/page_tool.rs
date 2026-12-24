//! Page tools: a program that gets pages as image files and returns them
//! changed. It is started for one batch of pages and ends with it, so a plugin
//! that is not used costs nothing.
//!
//! The contract is "a folder of images in, images of the same name out", so an
//! existing command-line tool needs no change to be used. `PLUGINS.md` is what
//! authors rely on.

use super::manifest::LocalizedText;
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

const INPUT: &str = "{in}";
const OUTPUT: &str = "{out}";
const SCALE: &str = "{scale}";
const MAX_ARGUMENTS: usize = 64;
const MAX_ARGUMENT_CHARS: usize = 600;
const SCALES: std::ops::RangeInclusive<u32> = 2..=8;
/// A page shown this much larger than a scale still counts as covered by it.
const SCALE_SLACK: f32 = 1.01;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PageToolKind {
    /// Returns the same picture with more pixels.
    Upscale,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PageToolContribution {
    pub id: String,
    /// Shown instead of the plugin's name.
    #[serde(default)]
    pub title: Option<LocalizedText>,
    pub kind: PageToolKind,
    /// The scales the tool can make, smallest first.
    pub scales: Vec<u32>,
    /// The program's arguments, one per entry.
    pub run: Vec<String>,
}

impl PageToolContribution {
    pub(super) fn validate(&self) -> Result<(), String> {
        let ascending = self.scales.windows(2).all(|pair| pair[0] < pair[1]);
        if self.scales.is_empty()
            || !ascending
            || self.scales.iter().any(|scale| !SCALES.contains(scale))
        {
            return Err(format!(
                "\"scales\" must list whole numbers from {} to {}, smallest first",
                SCALES.start(),
                SCALES.end()
            ));
        }
        validate_arguments("run", &self.run)?;
        let has = |placeholder| self.run.iter().any(|entry| entry.contains(placeholder));
        for placeholder in [INPUT, OUTPUT] {
            if !has(placeholder) {
                return Err(format!("\"run\" must contain {placeholder}"));
            }
        }
        if self.scales.len() > 1 && !has(SCALE) {
            return Err(format!(
                "\"run\" must contain {SCALE} when \"scales\" has more than one entry"
            ));
        }
        Ok(())
    }

    /// The scale to ask for when a page is shown `needed` times its own size:
    /// the smallest that is large enough, else the largest. `usable` leaves out
    /// scales whose picture could not be used.
    pub fn scale_for(&self, needed: f32, usable: impl Fn(u32) -> bool) -> Option<u32> {
        let usable = || self.scales.iter().copied().filter(|scale| usable(*scale));
        usable()
            .find(|scale| *scale as f32 * SCALE_SLACK >= needed)
            .or_else(|| usable().last())
    }

    /// The program's arguments for one run. Each entry stays one argument, so
    /// a folder name can never turn into another option.
    pub fn arguments(&self, input: &Path, output: &Path, scale: u32) -> Vec<OsString> {
        let scale = scale.to_string();
        self.run
            .iter()
            .map(|argument| {
                let mut built = OsString::new();
                let mut rest = argument.as_str();
                while let Some((at, placeholder)) = [INPUT, OUTPUT, SCALE]
                    .into_iter()
                    .filter_map(|placeholder| rest.find(placeholder).map(|at| (at, placeholder)))
                    .min()
                {
                    built.push(&rest[..at]);
                    match placeholder {
                        INPUT => built.push(input),
                        OUTPUT => built.push(output),
                        _ => built.push(&scale),
                    }
                    rest = &rest[at + placeholder.len()..];
                }
                built.push(rest);
                built
            })
            .collect()
    }
}

/// Where a page tool's program comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolProgram {
    /// The plugin's own `command`, inside its folder.
    Bundled(PathBuf),
    /// A program the user installs and chooses; this is its file name.
    Installed(String),
}

/// A page tool with what the app needs to show and run it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageTool {
    pub plugin_id: String,
    pub name: LocalizedText,
    pub program: ToolProgram,
    pub tool: PageToolContribution,
}

impl PageTool {
    /// Names this tool in the settings.
    pub fn key(&self) -> String {
        tool_key(&self.plugin_id, &self.tool.id)
    }
}

pub fn tool_key(plugin_id: &str, tool_id: &str) -> String {
    format!("{plugin_id}/{tool_id}")
}

/// A command as the user sees it before agreeing to it. Quotes show where an
/// argument with spaces begins and ends.
pub fn command_text(program: &str, arguments: &[String]) -> String {
    std::iter::once(program)
        .chain(arguments.iter().map(String::as_str))
        .map(|part| {
            if part.contains(' ') {
                format!("\"{part}\"")
            } else {
                part.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn validate_arguments(field: &str, arguments: &[String]) -> Result<(), String> {
    if arguments.len() > MAX_ARGUMENTS {
        return Err(format!("\"{field}\" has more than {MAX_ARGUMENTS} entries"));
    }
    arguments
        .iter()
        .try_for_each(|argument| validate_text(field, argument, MAX_ARGUMENT_CHARS))
}

/// These texts come from the plugin's author and are shown next to a command
/// the user agrees to, so nothing invisible or direction-changing may hide in
/// them.
pub(super) fn validate_text(field: &str, text: &str, max_chars: usize) -> Result<(), String> {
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
        return Err(format!("\"{field}\" must not be empty"));
    }
    if text.chars().count() > max_chars {
        return Err(format!("\"{field}\" is longer than {max_chars} characters"));
    }
    if text.contains(hidden) {
        return Err(format!("\"{field}\" contains invisible characters"));
    }
    Ok(())
}

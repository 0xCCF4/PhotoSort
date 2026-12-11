#![doc = include_str!("../README.md")]
#![allow(clippy::unnecessary_debug_formatting)]

use crate::analysis::exif2date::ExifDateType;
use crate::analysis::name_formatters::{
    BracketInfo, BracketingFormattingPriority, FileType, NameFormatterInvocationInfo,
};
use crate::analysis::time_zone::{TimeZone, ZonedDateTime};
use action::ActionMode;
use anyhow::{anyhow, Result};
use log::{debug, error, info, trace, warn};
use regex::{Regex, RegexBuilder};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::fs::{DirEntry, File};
use std::io::{BufReader, Read, Seek};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, LazyLock};

pub mod action;
pub mod analysis;
pub mod name;
pub mod sidecar;
pub mod target_plan;
#[doc(hidden)]
pub mod testutils;

#[cfg(test)]
mod tests;

/// `AnalysisType` is an enumeration that defines the different types of analysis that can be performed on a file.
///
/// # Variants
///
/// * `OnlyEmbedded` - Represents the action of analyzing a file based only on its Exif data/Video metadata.
/// * `OnlyName` - Represents the action of analyzing a file based only on its name.
/// * `EmbeddedThenName` - Represents the action of analyzing a file based first on its Exif data/Video metadata, then on its name if the Exif data/Video metadata is not sufficient.
/// * `NameThenEmbedded` - Represents the action of analyzing a file based first on its name, then on its Exif data/Video metadata if the name is not sufficient.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum AnalysisType {
    OnlyEmbedded,
    OnlyName,
    EmbeddedThenName,
    NameThenEmbedded,
}
/// Implementation of the `FromStr` trait for `AnalysisType`.
///
/// This allows a string to be parsed into the `AnalysisType` enum.
///
/// # Arguments
///
/// * `s` - A string slice that should be parsed into an `AnalysisType`.
///
/// # Returns
///
/// * `Result<Self, Self::Err>` - Returns `Ok(AnalysisType)` if the string could be parsed into an `AnalysisType`, `Err(anyhow::Error)` otherwise.
impl FromStr for AnalysisType {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        match s.to_lowercase().as_str() {
            "only_exif" | "exif" | "embedded" | "only_embedded" | "metadata" | "only_metadata"
            | "e" | "m" => Ok(AnalysisType::OnlyEmbedded),
            "only_name" | "name" | "n" => Ok(AnalysisType::OnlyName),
            "exif_then_name" | "exif_name" | "embedded_then_name" | "metadata_then_name" | "mn"
            | "en" => Ok(AnalysisType::EmbeddedThenName),
            "name_then_exif" | "name_exif" | "name_then_embedded" | "name_then_metadata" | "nm"
            | "ne" => Ok(AnalysisType::NameThenEmbedded),
            _ => Err(anyhow::anyhow!("Invalid analysis type")),
        }
    }
}

/// `AnalyzerSettings` is a struct that holds the settings for an `Analyzer`.
///
/// # Fields
/// * `analysis_type` - An `AnalysisType` that specifies the type of analysis to perform on a file.
/// * `exif_date_type` - Which EXIF date to use when analyzing photos. See [`ExifDateType`] for details.
/// * `source_dirs` - A vector of `Path` references that represent the source directories to analyze.
/// * `target_dir` - A `Path` reference that represents the target directory for the analysis results.
/// * `recursive_source` - A boolean that indicates whether to analyze source directories recursively.
/// * `dont_follow_symlinked_dirs` - A boolean that indicates whether symbolic links to directories are skipped during the recursive search.
/// * `dont_follow_symlinked_files` - A boolean that indicates whether symbolic links to files are skipped.
/// * `file_format` - A string that represents the target format of the files to analyze.
/// * `nodate_file_format` - A string that represent the target format of files with no date.
/// * `unknown_file_format` - An optional string that represents the target format of files not matching the list of extensions
/// * `date_format` - A string that represents the format of the dates in the files to analyze.
/// * `extensions` - A vector of strings that represent the file extensions to consider during analysis.
/// * `sidecar_extensions` - A vector of strings that represent the file extensions of sidecars. A file with such an extension belongs to a photo of the same directory, see [`sidecar`].
/// * `time_zone` - The time zone to assume when a file states no offset. See [`TimeZone`] for details.
/// * `output_time_zone` - The time zone that the file names show. See [`TimeZone`] for details.
/// * `action_type` - An `ActionMode` that specifies the type of action to perform on a file after analysis.
/// * `mkdir` - A boolean that indicates whether to create the target directory if it does not exist.
/// * `excluded_files` - A list of regexes to check if a file should be excluded from analysis.
/// * `included_files` - A list of regexes to check if a file should be included in the analysis. If this list is not empty, only files matching at least one of the regexes will be included.
/// * `bracketed_file_format` - Which data to select for formatting for non leaf path when the file is part of a bracketed set.
#[derive(Debug, Clone)]
pub struct AnalyzerSettings {
    pub analysis_type: AnalysisType,
    pub exif_date_type: ExifDateType,
    pub source_dirs: Vec<PathBuf>,
    pub target_dir: PathBuf,
    pub recursive_source: bool,
    /// Do not sort the file list before planning and do not sort directory entries.
    /// The result is then not reproducible. Ignored when `bracketed_file_format`
    /// is set, because the bracketing detection needs the sorted order. See
    /// [`AnalyzerSettings::sorted_order`].
    pub fast: bool,
    pub dont_follow_symlinked_dirs: bool,
    pub dont_follow_symlinked_files: bool,
    pub file_format: String,
    pub nodate_file_format: String,
    pub unknown_file_format: Option<String>,
    pub bracketed_file_format: Option<String>,
    pub date_format: String,
    pub bracketing_formatting: BracketingFormattingPriority,
    pub extensions: Vec<String>,
    pub sidecar_extensions: Vec<String>,
    pub time_zone: TimeZone,
    pub output_time_zone: TimeZone,
    #[cfg(feature = "video")]
    pub video_extensions: Vec<String>,
    pub action_type: ActionMode,
    pub mkdir: bool,
    pub excluded_files: Vec<Regex>,
    pub included_files: Vec<Regex>,
}

impl AnalyzerSettings {
    /// Whether the files must be processed in the sorted order of their paths.
    ///
    /// `--fast` gives up the sorted order to save time, but the bracketing
    /// detection looks for the files of a sequence next to each other in the file
    /// list. It therefore keeps the sorting.
    pub fn sorted_order(&self) -> bool {
        !self.fast || self.bracketed_file_format.is_some()
    }
}

/// Builds the regular expressions for the file include and exclude patterns.
///
/// `wildcards` holds patterns with wildcards. In a pattern, `*` matches any
/// number of characters except the path separator. `**` matches any number of
/// characters, including the path separator. Every wildcard pattern starts
/// with the path separator.
/// Both kinds of pattern are matched against a file path relative to the source
/// directory. `regexes` holds regular expressions that are used without change.
/// The result is the concatenation of both lists.
///
/// # Arguments
/// * `wildcards`: The wildcard patterns.
/// * `regexes`: The regular expressions.
/// * `ignore_case`: Whether the patterns ignore the case of the path.
///
/// # Returns
/// * `Result<Vec<Regex>>`: The compiled patterns.
///
/// # Errors
/// This function will return an error if:
/// * `**` follows `**` with a path separator in between.
/// * A regular expression is invalid.
pub fn build_file_patterns<A, B>(wildcards: A, regexes: B, ignore_case: bool) -> Result<Vec<Regex>>
where
    A: IntoIterator,
    A::Item: AsRef<str>,
    B: IntoIterator,
    B::Item: AsRef<str>,
{
    let wildcard_patterns = wildcards
        .into_iter()
        .map(|wildcard| wildcard_to_regex(wildcard.as_ref()))
        .collect::<Result<Vec<String>>>()?;
    wildcard_patterns
        .into_iter()
        .chain(regexes.into_iter().map(|regex| regex.as_ref().to_string()))
        .map(|pattern| {
            trace!("Compiling file pattern {pattern:?}");
            RegexBuilder::new(&pattern)
                .case_insensitive(ignore_case)
                .build()
                .map_err(|err| anyhow!("Invalid file pattern {pattern:?}: {err}"))
        })
        .collect()
}

/// Converts one wildcard pattern into an anchored regular expression.
fn wildcard_to_regex(pattern: &str) -> Result<String> {
    let separator = std::path::MAIN_SEPARATOR_STR;
    let escaped_separator = regex::escape(separator);
    if pattern.contains(format!("**{separator}**").as_str()) {
        return Err(anyhow!(
            "Invalid file pattern {pattern:?}: '**' must not follow '**' with a path separator in between"
        ));
    }
    Ok(format!(
        "^{}$",
        regex::escape(pattern)
            .replace(
                format!("{escaped_separator}\\*\\*{escaped_separator}").as_str(),
                "/.*?"
            )
            .replace(format!("{escaped_separator}\\*\\*").as_str(), "/.*?")
            .replace(format!("\\*\\*{escaped_separator}").as_str(), ".*?/")
            .replace("\\*\\*", ".*?")
            .replace("\\*", &format!("[^{escaped_separator}]*?"))
    ))
}

static RE_DETECT_NAME_FORMAT_COMMAND: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        r"\{([^}]*)}", // finds { ... } blocks
    )
    .expect("Failed to compile regex")
});

static RE_COMMAND_SPLIT: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        // splits command into modifiers:command; a colon after the "?" of a command
        // argument (e.g. "date?%H:%M") belongs to the argument and is not a separator
        r"^(([^:?]*):)?(.*)$",
    )
    .expect("Failed to compile regex")
});

/// `Analyzer` is a struct that represents an analyzer for files.
///
/// # Fields
///
/// * `name_transformers` - A list of `NameTransformer` objects that are used to transform the names of files during analysis.
/// * `name_formatters` - A list of `NameFormatter` objects that are used to generate the new names of files after analysis.
/// * `settings` - An `AnalyzerSettings` object that holds the settings for the `Analyzer`.
pub struct Analyzer {
    name_transformers:
        Vec<Box<dyn analysis::filename2date::FileNameToDateTransformer + Send + Sync>>,
    name_formatters: Vec<Box<dyn analysis::name_formatters::NameFormatter + Send + Sync>>,
    pub settings: AnalyzerSettings,
}

/// Implementation of methods for the `Analyzer` struct.
///
/// # Methods
///
/// * [`new`](#method.new) - Creates a new `Analyzer` with the given settings.
/// * [`add_transformer`](#method.add_transformer) - Adds a name transformer to the `Analyzer`.
/// * [`analyze_name`](#method.analyze_name) - Analyzes the name of a file.
/// * [`analyze_embedded_metadata`](#method.analyze_embedded_metadata) - Analyzes the Exif data/Video metadata of a file.
/// * [`analyze`](#method.analyze) - Analyzes a file based on the `Analyzer`'s settings.
/// * [`compose_file_name`](#method.compose_file_name) - Composes a file name based on the given date, name, and duplicate counter.
/// * [`do_file_action`](#method.do_file_action) - Performs the file action specified in the `Analyzer`'s settings on a file.
/// * [`is_valid_extension`](#method.is_valid_extension) - Checks if a file has a valid extension.
/// * [`rename_files_in_folder`](#method.rename_files_in_folder) - Renames files in a folder based on the `Analyzer`'s settings.
/// * [`run`](#method.run) - Runs the `Analyzer`, renaming files in the source directories based on the `Analyzer`'s settings.
impl Analyzer {
    /// Creates a new `Analyzer` with the given settings.
    ///
    /// # Arguments
    ///
    /// * `settings` - An `AnalyzerSettings` object that holds the settings for the `Analyzer`.
    ///
    /// # Returns
    ///
    /// * `Result<Analyzer>` - Returns `Ok(Analyzer)` if the `Analyzer` could be created successfully, `Err(anyhow::Error)` otherwise.
    ///
    /// # Errors
    ///
    /// * If the target directory does not exist.
    /// * If a source directory does not exist.
    /// * If an error occurs while getting the standard name transformers.
    pub fn new(settings: AnalyzerSettings) -> Result<Analyzer> {
        let analyzer = Analyzer {
            name_transformers: Vec::default(),
            name_formatters: Vec::default(),
            settings,
        };

        if !analyzer.settings.target_dir.exists() {
            return Err(anyhow!("Target directory does not exist"));
        }
        analyzer.check_extension_lists()?;
        for source in &analyzer.settings.source_dirs {
            if !source.exists() {
                return Err(anyhow!("Source directory {source:?} does not exist"));
            }
        }

        Ok(analyzer)
    }

    /// Refuses an extension that is a photo extension and a sidecar extension
    /// at the same time.
    ///
    /// Such a file has two meanings at once: the analysis sorts it on its own,
    /// and the pairing sorts it with its owner.
    ///
    /// # Errors
    ///
    /// Returns an error that names the first overlapping extension.
    fn check_extension_lists(&self) -> Result<()> {
        let sidecars = self
            .settings
            .sidecar_extensions
            .iter()
            .map(|extension| extension.to_lowercase())
            .collect::<HashSet<_>>();

        let photos = self.settings.extensions.iter();
        #[cfg(feature = "video")]
        let photos = photos.chain(&self.settings.video_extensions);

        let Some(overlap) = photos
            .map(|extension| extension.to_lowercase())
            .find(|extension| sidecars.contains(extension))
        else {
            return Ok(());
        };

        Err(anyhow!(
            "The extension {overlap:?} is in the extension list and in the sidecar extension list. Remove it from the extension list of the photos or videos: a sidecar is sorted together with the photo that owns it."
        ))
    }

    /// Adds a name transformer to the `Analyzer`.
    ///
    /// # Arguments
    /// * `transformer` - A `NameTransformer` object that is used to transform the names of files during analysis.
    pub fn add_transformer<
        T: 'static + analysis::filename2date::FileNameToDateTransformer + Send + Sync,
    >(
        &mut self,
        transformer: T,
    ) {
        self.name_transformers.push(Box::new(transformer));
    }

    /// Adds a name formatter to the `Analyzer`.
    ///
    /// # Arguments
    /// * `formatter` - A `NameFormatter` object that is used to generate the new names of files after analysis.
    pub fn add_formatter<T: 'static + analysis::name_formatters::NameFormatter + Send + Sync>(
        &mut self,
        formatter: T,
    ) {
        self.name_formatters.push(Box::new(formatter));
    }

    fn analyze_name(&self, name: &str) -> Result<(Option<ZonedDateTime>, String)> {
        let result = analysis::get_name_time(name, &self.name_transformers)?;
        match result {
            Some((time, name)) => Ok((Some(self.settings.time_zone.read(time)), name)),
            None => Ok((None, name.to_string())),
        }
    }

    fn analyze_photo_exif<S: Read + Seek>(
        file: S,
        date_type: ExifDateType,
        zone: TimeZone,
    ) -> Result<Option<ZonedDateTime>> {
        let exif_time = analysis::exif2date::get_exif_time(file, date_type, zone)?;
        Ok(exif_time)
    }

    #[cfg(feature = "video")]
    fn analyze_video_metadata<P: AsRef<Path>>(&self, path: P) -> Result<Option<ZonedDateTime>> {
        let video_time = analysis::video2date::get_video_time(path, self.settings.time_zone)?;
        Ok(video_time)
    }

    fn analyze_embedded_metadata<A: AsRef<Path>>(&self, path: A) -> Result<Option<ZonedDateTime>> {
        let path = path.as_ref();

        #[cfg(feature = "video")]
        let video = self.is_valid_video_extension(path.extension())?;
        let photo = self.is_valid_photo_extension(path.extension())?;

        #[cfg(feature = "video")]
        {
            if video && photo {
                return Err(anyhow::anyhow!("File has both photo and video extensions. Do not include the same extension in both settings"));
            }
        }

        if photo {
            let file = File::open(path)?;
            return Analyzer::analyze_photo_exif(
                &file,
                self.settings.exif_date_type,
                self.settings.time_zone,
            );
        }
        #[cfg(feature = "video")]
        if video {
            return self.analyze_video_metadata(path);
        }

        Err(anyhow::anyhow!("File extension is not valid"))
    }

    /// Analyzes a file for a date based on the `Analyzer`'s settings.
    ///
    /// # Arguments
    /// * `path` - A `PathBuf` that represents the path of the file to analyze.
    ///
    /// # Returns
    /// * `Result<(Option<ZonedDateTime>, String)>` - Returns a tuple containing an `Option<ZonedDateTime>` and a `String`.
    ///   The `Option<ZonedDateTime>` represents the date and time extracted from the file, if any,
    ///   with the offset that the input time zone gives it.
    ///   The `String` represents the transformed name of the file.
    ///
    /// # Errors
    /// This function will return an error if:
    /// * The file name cannot be retrieved or is invalid.
    /// * The file cannot be opened.
    /// * An error occurs during the analysis of the file's Exif data or name.
    pub fn analyze<A: AsRef<Path>>(&self, path: A) -> Result<(Option<ZonedDateTime>, String)> {
        let path = path.as_ref();

        let name = path
            .file_name()
            .ok_or(anyhow::anyhow!("No file name"))?
            .to_str()
            .ok_or(anyhow::anyhow!("Invalid file name"))?;

        let valid_extension = self
            .is_valid_extension(path.extension())
            .unwrap_or_else(|err| {
                warn!("Error checking file extension: {err}");
                false
            });
        if !valid_extension {
            warn!("Skipping file with invalid extension: {}", path.display());
            return Err(anyhow::anyhow!("Invalid file extension"));
        }

        Ok(match self.settings.analysis_type {
            AnalysisType::OnlyEmbedded => {
                let exif_result = self
                    .analyze_embedded_metadata(path)
                    .map_err(|e| anyhow!("Error analyzing embedded data: {e}"))?;
                let name_result = self.analyze_name(name);

                match name_result {
                    Ok((_, name)) => (exif_result, name),
                    Err(_err) => (exif_result, name.to_string()),
                }
            }
            AnalysisType::OnlyName => self.analyze_name(name)?,
            AnalysisType::EmbeddedThenName => {
                let metadata_result = self.analyze_embedded_metadata(path);
                let exif_result = match metadata_result {
                    Err(e) => {
                        warn!(
                            "Error analyzing embedded data: {} for {}",
                            e,
                            path.display()
                        );
                        info!("Falling back to name analysis");
                        None
                    }
                    Ok(date) => date,
                };
                let name_result = self.analyze_name(name);

                match exif_result {
                    Some(date) => match name_result {
                        Ok((_, name)) => (Some(date), name),
                        Err(_err) => (Some(date), name.to_string()),
                    },
                    None => name_result?,
                }
            }
            AnalysisType::NameThenEmbedded => {
                let name_result = self.analyze_name(name)?;
                if name_result.0.is_none() {
                    // Same handling as for `EmbeddedThenName`: if neither the name nor the
                    // embedded data provide a date, the file has no date. It is not an error.
                    let embedded_result = match self.analyze_embedded_metadata(path) {
                        Err(e) => {
                            warn!(
                                "Error analyzing embedded data: {} for {}",
                                e,
                                path.display()
                            );
                            None
                        }
                        Ok(date) => date,
                    };
                    (embedded_result, name_result.1)
                } else {
                    name_result
                }
            }
        })
    }

    /// Replaces {name}, {date}, ... in a format with actual values
    fn replace_filepath_parts<'a, 'b>(
        &self,
        format_string: &'b str,
        info: &'a NameFormatterInvocationInfo,
    ) -> Result<String> {
        #[derive(Debug)]
        enum FormatString<'a> {
            Literal(String),
            Command(&'a str, String),
        }
        impl FormatString<'_> {
            fn formatted_string(self) -> String {
                match self {
                    FormatString::Literal(str) | FormatString::Command(_, str) => str,
                }
            }
        }

        let detect_commands = RE_DETECT_NAME_FORMAT_COMMAND.captures_iter(format_string);

        let mut final_string: Vec<FormatString<'b>> = Vec::new();

        let mut current_string_index = 0;
        for capture in detect_commands {
            let match_all = capture.get(0).expect("Capture group 0 should always exist");
            let start = match_all.start();
            let end = match_all.end();

            if start > current_string_index {
                final_string.push(FormatString::Literal(
                    format_string[current_string_index..start].to_string(),
                ));
            }

            // {prefix:cmd}
            // let full_match_string = match_all.as_str();
            // prefix:cmd
            let inner_command_string = capture
                .get(1)
                .expect("Capture group 2 should always exist")
                .as_str();

            let inner_command_capture = RE_COMMAND_SPLIT
                .captures(inner_command_string)
                .expect("Should always match");

            // prefix
            let command_modifier = inner_command_capture.get(2).map_or("", |x| x.as_str());
            // cmd
            let actual_command = inner_command_capture.get(3).map_or("", |x| x.as_str());

            let mut found_command = false;

            for formatter in &self.name_formatters {
                if let Some(matched) = formatter.argument_template().captures(actual_command) {
                    let mut command_substitution = match formatter.replacement_text(matched, info) {
                        Ok(replaced_text) => replaced_text,
                        Err(err) => {
                            return Err(anyhow!("Failed to format the file name with the given format string: {actual_command:?}. Got error: {{{err}}}"));
                        }
                    };

                    if !command_substitution.is_empty() && !command_modifier.is_empty() {
                        // prefix_substitution
                        command_substitution = format!("{command_modifier}{command_substitution}");
                    }
                    found_command = true;
                    final_string.push(FormatString::Command(
                        inner_command_string,
                        command_substitution,
                    ));
                    break;
                }
            }

            if !found_command {
                return Err(anyhow!("Failed to format file name with the given format string. There exists no formatter for the format command: {{{actual_command}}}"));
            }

            current_string_index = end;
        }
        if format_string.len() > current_string_index {
            final_string.push(FormatString::Literal(
                format_string[current_string_index..].to_string(),
            ));
        }

        trace!("Parsed format string {format_string:?} to");
        for part in &final_string {
            match part {
                FormatString::Literal(str) => trace!(" - Literal: {str:?}"),
                FormatString::Command(cmd, str) => trace!(" - Command: {cmd:?}\t{str:?}"),
            }
        }

        Ok(final_string
            .into_iter()
            .map(FormatString::formatted_string)
            .collect::<String>())
    }

    /// Performs the file action specified in the `Analyzer`'s settings on one
    /// photo and the sidecars it owns.
    ///
    /// This is the single unit path: it analyses, plans, and executes one unit
    /// before the next file is touched, so memory stays constant. For a batch of
    /// files use [`target_plan::Planner`] instead, which resolves all names before
    /// the first action runs.
    ///
    /// # Arguments
    ///
    /// * `unit`: The photo and the sidecars that belong to it.
    /// * `bracket_info`: The information regarding file bracketing. Can be extracted with the `get_bracketing_info` method.
    /// * `shared`: The sidecars shared by several photos that wait for their
    ///   other photos. Use one value for the whole run, and report
    ///   [`sidecar::SharedSidecars::unsorted`] at its end.
    ///
    /// # Returns
    ///
    /// * `Result<()>` - Returns `Ok(())` if the file action could be performed successfully, `Err(anyhow::Error)` otherwise.
    ///
    /// # Errors
    ///
    /// This function will return an error if:
    /// * The analysis of the file fails.
    /// * An IO error occurs while analyzing the date
    /// * An IO error occurs while doing the file action
    pub fn run_file(
        &self,
        unit: &sidecar::SourceFile,
        bracket_info: &Option<BracketInfo>,
        shared: &mut sidecar::SharedSidecars,
    ) -> Result<()> {
        let path = unit.path.as_path();

        let mut data = match self.analyze_context(path) {
            Ok(None) => {
                unit.report_unplanned_sidecars("the photo was skipped");
                return Ok(());
            }
            Ok(Some(mut result)) => {
                result.bracket_info = bracket_info.as_ref();
                result
            }
            Err(err) => {
                unit.report_unplanned_sidecars("the analysis of the photo failed");
                error!("Error analyzing file {}: {err}", path.display());
                return Err(anyhow!("Error analyzing file: {err}"));
            }
        };

        let mut planner = target_plan::Planner::streaming(self);
        let planning = match planner.resolve_unit(unit, &mut data, shared) {
            Ok(planning) => planning,
            Err(err) => {
                unit.report_unplanned_sidecars("an error occurred while computing photo path");
                return Err(err);
            }
        };

        for (source, err) in &planning.errors {
            error!("Error processing file {}: {err}", source.display());
        }
        self.execute_unit(&planning)
    }

    /// Computes the target path of a file from its analysis result.
    ///
    /// This does not touch the file system. Two calls with the same analysis
    /// result and the same `duplicate_counter` return the same path.
    ///
    /// # Arguments
    ///
    /// * `data` - The analysis result of the file.
    ///
    /// # Returns
    ///
    /// * `Result<PathBuf>` - The target path, or an error if the format string
    ///   cannot be formatted.
    ///
    /// # Errors
    ///
    /// Returns an error if no format string is configured for this kind of file
    /// or if a part of the format string cannot be replaced.
    pub fn target_path(&self, data: &NameFormatterInvocationInfo) -> Result<PathBuf> {
        let format_string = if data.file_type == FileType::None {
            self.settings
                .unknown_file_format
                .as_ref()
                .ok_or(anyhow!("No unknown format string specified"))?
                .as_str()
        } else if let (Some(bracket_info), Some(_)) =
            (&self.settings.bracketed_file_format, &data.bracket_info)
        {
            bracket_info.as_str()
        } else if data.date.is_some() {
            self.settings.file_format.as_str()
        } else {
            self.settings.nodate_file_format.as_str()
        };

        let path_split: Vec<_> = format_string.split('/').collect();
        let len = path_split.len();
        let path_split: Vec<_> = path_split
            .into_iter()
            .enumerate()
            .map(|(index, component)| {
                let is_leaf = index == len - 1;
                let bracketing_info = data.bracket_info;

                if let Some(bracketing_info) = bracketing_info {
                    if is_leaf {
                        self.replace_filepath_parts(component, data)
                    } else {
                        match self.settings.bracketing_formatting {
                            BracketingFormattingPriority::First => {
                                if let Some(bracketed_format) = &bracketing_info.analysis_first {
                                    let mut bracketed_format = bracketed_format.as_ref().clone();
                                    bracketed_format.bracket_info = Some(bracketing_info);
                                    self.replace_filepath_parts(component, &bracketed_format)
                                } else {
                                    self.replace_filepath_parts(component, data)
                                }
                            }
                            BracketingFormattingPriority::Last => {
                                if let Some(bracketed_format) = &bracketing_info.analysis_last {
                                    let mut bracketed_format = bracketed_format.as_ref().clone();
                                    bracketed_format.bracket_info = Some(bracketing_info);
                                    self.replace_filepath_parts(component, &bracketed_format)
                                } else {
                                    self.replace_filepath_parts(component, data)
                                }
                            }
                            BracketingFormattingPriority::Current => {
                                self.replace_filepath_parts(component, data)
                            }
                        }
                    }
                } else {
                    self.replace_filepath_parts(component, data)
                }
            })
            .collect();

        for entry in &path_split {
            if let Err(err) = entry {
                return Err(anyhow!("Failed to format filename: {err}"));
            }
        }
        let path_split = path_split.into_iter().map(Result::unwrap);

        let mut target_path = self.settings.target_dir.clone();
        for path_component in path_split {
            let component = path_component.replace(['/', '\\'], "");
            if component != ".." {
                target_path.push(component);
            }
        }
        Ok(target_path)
    }

    /// Analyzes a file and returns the analysis context, which includes the file path, whether it's an unknown file, the extracted date, and the information for name formatting.
    ///
    /// # Arguments
    /// * `path` - A `PathBuf` that represents the path of the file to analyze.
    ///
    /// # Returns
    /// * `Some<(bool, NameFormatterInvocationInfo)>` - true=unknown file, false=known file, and the information for name formatting if the analysis was successful.
    /// * `None` - If the file should be skipped (e.g., due to invalid extension and no unknown format specified).
    ///
    /// # Errors
    /// This function will return an error if:
    /// * The file name cannot be retrieved or is invalid.
    /// * The file cannot be opened.
    /// * An error occurs during the analysis of the file's Exif data or name.
    pub fn analyze_context<P: AsRef<Path>>(
        &self,
        path: P,
    ) -> Result<Option<NameFormatterInvocationInfo<'static>>> {
        let path = path.as_ref();
        let valid_ext = self.is_valid_extension(path.extension());
        let is_unknown_file = match valid_ext {
            Ok(false) => {
                if self.settings.unknown_file_format.is_none() {
                    info!(
                        "Skipping file because extension is not in the list and no unknown format specified: {}",
                        path.display()
                    );
                    return Ok(None);
                }

                debug!("Processing unknown file: {}", path.display());
                true
            }
            Ok(true) => {
                debug!("Processing file: {}", path.display());
                false
            }
            Err(err) => {
                warn!("Error checking file extension: {err}");
                return Ok(None);
            }
        };

        let (date, cleaned_name) = if is_unknown_file {
            (
                None,
                path.with_extension("")
                    .file_name()
                    .ok_or(anyhow::anyhow!("No file name"))?
                    .to_str()
                    .ok_or(anyhow::anyhow!("Invalid file name"))?
                    .to_string(),
            )
        } else {
            let (date, cleaned_name) = self.analyze(path).map_err(|err| {
                error!("Error extracting date: {err}");
                err
            })?;
            let cleaned_name = name::clean_image_name(cleaned_name.as_str());

            debug!("Analysis results: Date: {date:?}, Cleaned name: {cleaned_name:?}",);

            if date.is_none() {
                warn!("No date was derived for file {}.", path.display());
            }

            (date, cleaned_name)
        };

        let date = date.map(|date| self.settings.output_time_zone.apply(date));

        let date_string = match date {
            None => "NODATE".to_string(),
            Some(date) => date.format(&self.settings.date_format).to_string(),
        };

        let mut ftype = FileType::None;
        if self.is_valid_photo_extension(path.extension())? {
            ftype = FileType::Image;
        }
        #[cfg(feature = "video")]
        if self.is_valid_video_extension(path.extension())? {
            ftype = FileType::Video;
        }

        let file_name_info = NameFormatterInvocationInfo {
            date,
            date_string,
            date_default_format: self.settings.date_format.clone(),
            bracketing_formatting: self.settings.bracketing_formatting,
            file_type: ftype,
            cleaned_name,
            duplicate_counter: None,
            extension: path
                .extension()
                .map_or(String::new(), |ext| ext.to_string_lossy().to_string()),
            bracket_info: None,
            original_name: path
                .with_extension("")
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string(),
            original_filename: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string(),
        };
        Ok(Some(file_name_info))
    }

    /// Checks if a file has a valid photo extension.
    ///
    /// # Arguments
    /// * `ext` - An `Option<&OsStr>` that represents the file extension to check.
    ///
    /// # Returns
    /// * `Result<bool>` - Returns `Ok(true)` if the file has a valid photo extension, `Ok(false)` if it does not
    ///
    /// # Errors
    /// This function will return an error if:
    /// * The file extension is not valid UTF-8.
    pub fn is_valid_photo_extension(&self, ext: Option<&OsStr>) -> Result<bool> {
        match ext {
            None => Ok(false),
            Some(ext) => {
                let ext = ext
                    .to_str()
                    .ok_or(anyhow::anyhow!("Invalid file extension"))?
                    .to_lowercase();
                Ok(self
                    .settings
                    .extensions
                    .iter()
                    .any(|valid_ext| ext == valid_ext.to_lowercase()))
            }
        }
    }

    /// Checks if a file has a valid video extension.
    ///
    /// # Arguments
    /// * `ext` - An `Option<&OsStr>` that represents the file extension to check.
    ///
    /// # Returns
    /// * `Result<bool>` - Returns `Ok(true)` if the file has a valid video extension, `Ok(false)` if it does not
    ///
    /// # Errors
    /// This function will return an error if:
    /// * The file extension is not valid UTF-8.
    #[cfg(feature = "video")]
    pub fn is_valid_video_extension(&self, ext: Option<&OsStr>) -> Result<bool> {
        match ext {
            None => Ok(false),
            Some(ext) => {
                let ext = ext
                    .to_str()
                    .ok_or(anyhow::anyhow!("Invalid file extension"))?
                    .to_lowercase();
                Ok(self
                    .settings
                    .video_extensions
                    .iter()
                    .any(|valid_ext| ext == valid_ext.to_lowercase()))
            }
        }
    }

    /// Checks if a file has a valid extension (photo or video).
    ///
    /// # Arguments
    /// * `ext` - An `Option<&OsStr>` that represents the file extension to check.
    ///
    /// # Returns
    /// * `Result<bool>` - Returns `Ok(true)` if the file has a valid extension, `Ok(false)` if it does not
    ///
    /// # Errors
    /// This function will return an error if:
    /// * The file extension is not valid UTF-8.
    pub fn is_valid_extension(&self, ext: Option<&OsStr>) -> Result<bool> {
        let valid_photo = self.is_valid_photo_extension(ext)?;
        #[cfg(feature = "video")]
        let valid_video = self.is_valid_video_extension(ext)?;
        #[cfg(not(feature = "video"))]
        let valid_video = false;
        Ok(valid_photo || valid_video)
    }

    /// Finds all files in a source directory and its subdirectories.
    ///
    /// The patterns in [`AnalyzerSettings::excluded_files`] and
    /// [`AnalyzerSettings::included_files`] are matched against the path of a
    /// file relative to `directory`, prefixed by the main path separator. This
    /// holds for files in subdirectories as well, so a file `sub/photo.jpg` in
    /// the source directory `C` is matched as `/sub/photo.jpg`.
    ///
    /// Symbolic links are followed. A file behind a link is matched with the
    /// path under which it appears in the source directory. A link
    /// `C/link.jpg` to `C/sub/photo.jpg` is therefore matched as `/link.jpg`.
    /// The path in `result` is the resolved path of the file.
    ///
    /// A file that the scan finds more than once, for example through a link and
    /// directly, is added to `result` once. The comparison uses the resolved
    /// path in `visited_paths`, so two names of the same file count as one file.
    /// A directory that is reached by several routes is scanned for each route,
    /// because the patterns can differ for each of them. A link that points to
    /// one of its parent directories is skipped, so a link cycle ends.
    ///
    /// A photo and the sidecars it owns form one [`sidecar::SourceFile`]. Only a
    /// file with a photo or video extension can own sidecars, and only in its
    /// own directory. The pairing is the task of `Analyzer::pair_sidecars`.
    ///
    /// # Arguments
    /// * `directory`: The directory to search for files.
    /// * `recursive`: A boolean that indicates whether to search subdirectories.
    /// * `visited_paths`: The set of resolved file paths that were already
    ///   collected. It is shared across all source directories. Pass an empty set
    ///   on start.
    /// * `result`: A mutable reference to a vector of [`sidecar::SourceFile`]
    ///   objects that will hold the results.
    ///
    /// # Errors
    /// This function will return an error if:
    /// * The directory cannot be read or other IO errors occur.
    /// * The canonical path of the directory cannot be determined.
    ///
    /// A file whose canonical path cannot be determined (for example a symbolic link to a missing
    /// target) is skipped with a warning. It does not stop the scan.
    pub fn find_files_in_source<P: AsRef<Path>>(
        &self,
        directory: P,
        recursive: bool,
        visited_paths: &mut HashSet<PathBuf>,
        result: &mut Vec<sidecar::SourceFile>,
    ) -> Result<()> {
        let mut ancestors = HashSet::new();
        self.find_files_in_dir(
            directory.as_ref(),
            Path::new(""),
            recursive,
            visited_paths,
            &mut ancestors,
            result,
        )
    }

    /// Recursive helper of [`Analyzer::find_files_in_source`].
    ///
    /// `relative_directory` is the path of `directory` relative to the source
    /// directory the scan started in. The include and exclude patterns are
    /// matched against the file path relative to that source directory, built
    /// from the names of the directory entries. Following a link does not
    /// change this path.
    ///
    /// The whole directory is classified before the first unit is emitted,
    /// because the sidecar pairing needs the names of every entry. See
    /// `Analyzer::pair_sidecars`.
    ///
    /// `visited_paths` holds the resolved file paths that are already in
    /// `result`. `ancestors` holds the resolved paths of the directories on the
    /// current path to the root. A link back to one of them causes endless
    /// recursion, so the scan skips it.
    fn find_files_in_dir(
        &self,
        directory: &Path,
        relative_directory: &Path,
        recursive: bool,
        visited_paths: &mut HashSet<PathBuf>,
        ancestors: &mut HashSet<PathBuf>,
        result: &mut Vec<sidecar::SourceFile>,
    ) -> Result<()> {
        let canonical_directory = directory.canonicalize()?;
        if !ancestors.insert(canonical_directory.clone()) {
            debug!(
                "Skipping symbolic link that points to a parent directory: {}",
                directory.display()
            );
            return Ok(());
        }

        let mut entries = fs::read_dir(directory)?.collect::<Vec<std::io::Result<DirEntry>>>();
        if self.settings.sorted_order() {
            entries.sort_by(|a, b| match (a, b) {
                (Ok(a), Ok(b)) => a.path().cmp(&b.path()),
                (Err(_), Ok(_)) => Ordering::Less,
                (Ok(_), Err(_)) => Ordering::Greater,
                (Err(_), Err(_)) => Ordering::Equal,
            });
        }

        let entries = entries
            .into_iter()
            .map(|entry| self.classify_entry(entry?, relative_directory))
            .collect::<std::io::Result<Vec<ScanEntry>>>()?;
        let pairings = self.pair_sidecars(&entries);
        // The position in `result` of the unit of each owner entry.
        let mut units = HashMap::new();

        for (position, entry) in entries.iter().enumerate() {
            if entry.is_dir {
                if !recursive {
                    continue;
                }
                if entry.is_symlink && self.settings.dont_follow_symlinked_dirs {
                    debug!(
                        "Skipping symbolic link to directory: {}",
                        entry.path.display()
                    );
                    continue;
                }
                debug!("Processing subfolder: {}", entry.path.display());
                self.find_files_in_dir(
                    &entry.path,
                    &entry.relative_path,
                    recursive,
                    visited_paths,
                    ancestors,
                    result,
                )?;
                continue;
            }

            if entry.skipped {
                debug!("Skipping symbolic link to file: {}", entry.path.display());
                continue;
            }

            if pairings.claimed[position] {
                trace!("Claimed as a sidecar: {}", entry.path.display());
                continue;
            }

            if !entry.included {
                continue;
            }

            if entry.is_sidecar {
                info!(
                    "The sidecar {} has no photo of the same name in its directory, so it is not sorted as a sidecar.",
                    entry.path.display()
                );
            }

            let Some(path) = claim_path(&entry.path, visited_paths, "file") else {
                continue;
            };
            trace!(" -> Included file: {path:?}");

            let sidecars = pairings.sidecars[position]
                .iter()
                .filter_map(|(sidecar_position, form)| {
                    let path =
                        claim_path(&entries[*sidecar_position].path, visited_paths, "sidecar")?;
                    trace!(" - Sidecar: {path:?}");
                    Some(sidecar::Sidecar::new(path, *form))
                })
                .collect();

            units.insert(position, result.len());
            result.push(sidecar::SourceFile {
                path,
                sidecars,
                shared: Vec::new(),
            });
        }

        for (sidecar_position, owners) in &pairings.shared {
            let owners = owners
                .iter()
                .filter_map(|owner| units.get(owner).copied())
                .collect::<Vec<_>>();
            if owners.is_empty() {
                continue;
            }
            let Some(path) = claim_path(&entries[*sidecar_position].path, visited_paths, "sidecar")
            else {
                continue;
            };
            trace!(" - Shared sidecar: {path:?}");

            let shared = Arc::new(sidecar::SharedSidecar {
                sidecar: sidecar::Sidecar::new(path, sidecar::SidecarForm::Stem),
                owners: owners
                    .iter()
                    .map(|unit| result[*unit].path.clone())
                    .collect(),
            });
            for unit in owners {
                result[unit].shared.push(Arc::clone(&shared));
            }
        }

        ancestors.remove(&canonical_directory);
        Ok(())
    }

    /// Reads one directory entry and decides how the scan treats it.
    fn classify_entry(
        &self,
        entry: DirEntry,
        relative_directory: &Path,
    ) -> std::io::Result<ScanEntry> {
        let path = entry.path();
        let file_type = entry.file_type()?;
        let name = entry.file_name();
        let relative_path = relative_directory.join(&name);
        let is_symlink = file_type.is_symlink();
        let is_dir = if is_symlink {
            path.is_dir()
        } else {
            file_type.is_dir()
        };

        let skipped = !is_dir && is_symlink && self.settings.dont_follow_symlinked_files;
        let (matches_include, excluded) = if is_dir || skipped {
            (false, false)
        } else {
            self.match_file_patterns(&relative_path)
        };
        let included = matches_include && !excluded;
        let extension = Path::new(&name).extension();
        let is_owner = included && self.is_valid_extension(extension).unwrap_or(false);
        let is_sidecar = !is_dir && self.is_sidecar_extension(extension);

        Ok(ScanEntry {
            path,
            name,
            relative_path,
            is_dir,
            is_symlink,
            skipped,
            included,
            excluded,
            is_owner,
            is_sidecar,
        })
    }

    /// Whether `extension` is in [`AnalyzerSettings::sidecar_extensions`],
    /// ignoring case.
    fn is_sidecar_extension(&self, extension: Option<&OsStr>) -> bool {
        let Some(extension) = extension.and_then(OsStr::to_str) else {
            return false;
        };
        self.settings
            .sidecar_extensions
            .iter()
            .any(|sidecar| sidecar.eq_ignore_ascii_case(extension))
    }

    /// Checks the include and exclude patterns for a file of a source directory.
    ///
    /// Returns whether an include pattern matches, or there is none, and
    /// whether an exclude pattern matches.
    fn match_file_patterns(&self, relative_path: &Path) -> (bool, bool) {
        let path_no_prefix = format!(
            "{}{}",
            std::path::MAIN_SEPARATOR_STR,
            relative_path.display()
        );
        trace!("Found file: {path_no_prefix}");

        let mut include_it = self.settings.included_files.is_empty();
        for include_pattern in &self.settings.included_files {
            let matching = include_pattern.is_match(path_no_prefix.as_str());
            trace!(
                " - Include pattern: {} {}",
                include_pattern.as_str(),
                if matching { "[INCLUDE]" } else { "" }
            );
            include_it = include_it || matching;
        }

        let mut exclude_it = false;
        for exclude_pattern in &self.settings.excluded_files {
            let matching = exclude_pattern.is_match(path_no_prefix.as_str());
            trace!(
                " - Exclude pattern: {} {}",
                exclude_pattern.as_str(),
                if matching { "[EXCLUDE]" } else { "" }
            );
            exclude_it = exclude_it || matching;
        }

        (include_it, exclude_it)
    }

    /// Pairs the entries of one directory with the sidecars they own.
    ///
    /// Only an entry that passes the patterns and has a photo or video
    /// extension can own a sidecar. A sidecar does not need to match an include
    /// pattern, because it follows its photo, but an exclude pattern that
    /// matches it keeps it in place.
    fn pair_sidecars(&self, entries: &[ScanEntry]) -> Pairings {
        let mut pairings = Pairings {
            sidecars: vec![Vec::new(); entries.len()],
            shared: Vec::new(),
            claimed: vec![false; entries.len()],
        };
        if self.settings.sidecar_extensions.is_empty() {
            return pairings;
        }

        let mut index = sidecar::NameIndex::default();
        let mut owners_per_stem: HashMap<String, usize> = HashMap::new();
        for (position, entry) in entries.iter().enumerate() {
            if entry.is_dir {
                continue;
            }
            index.add(&entry.name, position);
            if !entry.is_owner {
                continue;
            }
            let stem = Path::new(&entry.name).file_stem().unwrap_or_default();
            *owners_per_stem
                .entry(stem.to_string_lossy().to_lowercase())
                .or_default() += 1;
        }

        let claimable = |position: usize| {
            let entry = &entries[position];
            if entry.skipped || entry.excluded {
                debug!(
                    "Not pairing the sidecar {}: it is excluded or skipped by the symlink options",
                    entry.path.display()
                );
                return false;
            }
            true
        };

        // By position of the sidecar, the positions of the owners that share it.
        let mut shared: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for (position, entry) in entries.iter().enumerate() {
            if !entry.is_owner {
                continue;
            }
            let pairing = sidecar::pair(
                &entry.name,
                &self.settings.sidecar_extensions,
                &index,
                &owners_per_stem,
            );
            for (sidecar_position, form) in pairing.sidecars {
                if pairings.claimed[sidecar_position] || !claimable(sidecar_position) {
                    continue;
                }
                pairings.claimed[sidecar_position] = true;
                pairings.sidecars[position].push((sidecar_position, form));
            }
            for sidecar_position in pairing.shared {
                shared.entry(sidecar_position).or_default().push(position);
            }
        }

        for (sidecar_position, owners) in shared {
            if pairings.claimed[sidecar_position] || !claimable(sidecar_position) {
                continue;
            }
            pairings.claimed[sidecar_position] = true;
            pairings.shared.push((sidecar_position, owners));
        }

        pairings
    }
}

/// Records the resolved path of a file found by the scan in `visited_paths`.
///
/// Returns `None` when the path cannot be resolved, or when the scan already
/// found the file under another name.
fn claim_path(path: &Path, visited_paths: &mut HashSet<PathBuf>, kind: &str) -> Option<PathBuf> {
    let resolved = match path.canonicalize() {
        Ok(resolved) => resolved,
        Err(err) => {
            warn!("Skipping {kind} {}: {err}", path.display());
            return None;
        }
    };
    if !visited_paths.insert(resolved.clone()) {
        debug!(
            "Skipping {kind} that was already found: {}",
            resolved.display()
        );
        return None;
    }
    Some(resolved)
}

/// One entry of a directory, as the scan sees it.
struct ScanEntry {
    /// The path of the entry.
    path: PathBuf,
    /// The file name of the entry.
    name: OsString,
    /// The path relative to the source directory.
    relative_path: PathBuf,
    /// Whether the entry is a directory, following a symbolic link.
    is_dir: bool,
    /// Whether the entry itself is a symbolic link.
    is_symlink: bool,
    /// Whether the symlink options leave the entry alone.
    skipped: bool,
    /// Whether the entry passes the include and exclude patterns.
    included: bool,
    /// Whether an exclude pattern matches the entry.
    excluded: bool,
    /// Whether the entry is a photo or a video that can own sidecars.
    is_owner: bool,
    /// Whether the entry is a file with a sidecar extension.
    is_sidecar: bool,
}

/// The sidecars that the entries of one directory own.
#[derive(Default)]
struct Pairings {
    /// For each entry position, the sidecars it owns alone, as the position of
    /// the sidecar entry and the form of its name.
    sidecars: Vec<Vec<(usize, sidecar::SidecarForm)>>,
    /// The sidecars shared by several owners, as the position of the sidecar
    /// entry and the positions of its owners.
    shared: Vec<(usize, Vec<usize>)>,
    /// For each entry position, whether an owner claimed the entry.
    claimed: Vec<bool>,
}

mod exifutils;

pub struct BracketEXIFInformation {
    pub index: u32,
}

pub(crate) fn streams_equal<R1: Read, R2: Read>(a: R1, b: R2) -> std::io::Result<bool> {
    let mut a = BufReader::new(a);
    let mut b = BufReader::new(b);

    let mut buf_a = [0u8; 8192];
    let mut buf_b = [0u8; 8192];

    loop {
        let read_a = a.read(&mut buf_a)?;
        let read_b = b.read(&mut buf_b)?;

        if read_a != read_b {
            return Ok(false);
        }

        if read_a == 0 {
            return Ok(true);
        }

        if buf_a[..read_a] != buf_b[..read_b] {
            return Ok(false);
        }
    }
}

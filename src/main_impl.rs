use crate::indicatif_log_bridge::LogWrapper;
use chrono::Utc;
use clap::{Command, CommandFactory, Parser};
use clap_complete::{generate, Generator, Shell};
use fern::colors::{Color, ColoredLevelConfig};
use indicatif::{MultiProgress, ProgressBar, ProgressStyle};
use log::{debug, error, info, trace, warn, LevelFilter};
use photo_sort::analysis::bracketed::get_bracketing_info;
use photo_sort::analysis::exif2date::ExifDateType;
use photo_sort::analysis::name_formatters::{BracketInfo, BracketingFormattingPriority};
use photo_sort::analysis::time_zone::TimeZone;
use photo_sort::sidecar::{SharedSidecars, SourceFile};
use photo_sort::target_plan::{AnalyzedFile, Planner};
use photo_sort::{action, build_file_patterns, AnalysisType, Analyzer, BracketEXIFInformation};
use regex::Regex;
use std::collections::{HashSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::mpsc::channel;
use std::sync::Arc;
use threadpool::ThreadPool;

/// A simple command line tool to sort photos by date.
#[derive(Parser, Debug)]
#[command(
    version,
    about,
    long_about = "A tool to rename and sort photos/videos by its EXIF date/metadata. It tries to extract the date
from the EXIF data or file name and renames the image file according to a given
format string."
)]
#[allow(clippy::struct_excessive_bools)]
struct Arguments {
    /// The source directory to read the photos from.
    #[arg(short, long, alias = "source_dir", num_args = 1.., required = true)]
    source_dir: Vec<String>,
    /// The target directory to write the sorted photos to.
    #[arg(short, long, alias = "target_dir")]
    target_dir: String,
    /// Whether to search the source directories recursively.
    /// If the flag is not set only immediate children of the source directories are considered.
    #[arg(short, long, default_value = "false")]
    recursive: bool,
    /// If set, symbolic links are not followed at all: neither links to directories nor links to files.
    /// This is the same as setting `--dont-follow-symlinked-dirs` and `--dont-follow-symlinked-files` together.
    #[arg(long, alias = "dont_follow_symlinks", default_value = "false")]
    dont_follow_symlinks: bool,
    /// If set, symbolic links to directories are not followed during the recursive search.
    /// If a linked directory is also reached by a real path, its files are processed from that path only.
    #[arg(long, alias = "dont_follow_symlinked_dirs", default_value = "false")]
    dont_follow_symlinked_dirs: bool,
    /// If set, symbolic links to files are skipped. If the target of a skipped link is also reached by a
    /// real path, that path is processed.
    #[arg(long, alias = "dont_follow_symlinked_files", default_value = "false")]
    dont_follow_symlinked_files: bool,
    /// Date format string to use as default date format.
    /// See <https://docs.rs/chrono/latest/chrono/format/strftime/index.html> for more information.
    #[arg(long, alias = "date_format", default_value = "%Y%m%d-%H%M%S")]
    date_format: String,
    /// The target file format. Everything outside a {...} block is copied as is. The target file format may contain "/" to
    /// indicate that the file should be placed in a subdirectory. Use the `--mkdir` flag to create the subdirectories.
    /// `{name}` is replaced with a filename without the date part.
    /// `{original_name}` is replaced with the original filename without modification (without extension).
    /// `{original_filename}` is replaced with the original filename without modification (with extension).
    /// `{dup}` is replaced with a number if a file with the target name already exists.
    /// `{date}` is replaced with the date string, formatted according to the `date_format` parameter.
    /// `{date?format}` is replaced with the date string, formatted according to the "format" parameter. See <https://docs.rs/chrono/latest/chrono/format/strftime/index.html> for more information.
    /// `{type}` is replaced with MOV or IMG.
    /// `{type?img,vid}` is replaced with `img` if the file is an image, `vid` if the file is a video. Note that, when using other types than IMG or MOV,
    /// and rerunning the program again, the custom type will be seen as part of the file name.
    /// `{ext?upper/lower/copy}` is replaced with the original file extension. If `?upper` or `?lower` is specified, the extension will be made lower/upper case.
    ///      leaving out `?...` or using `copy` copies the original file extension.
    /// Commands of the form {label:cmd} are replaced by {cmd}; if the replacement string is not empty then a prefix of "label" is added.
    /// This might be useful to add separators only if there is e.g. a {dup} part.
    #[arg(
        short,
        long,
        alias = "file_format",
        default_value = "{type}{_:date}{-:name}{-:dup}.{ext}"
    )]
    file_format: String,
    /// The target format for files that have no date. The `analysis_mode` allows specifying which method
    /// should be used to derive a date for a file. See the `file_format` option for an extensive description of possible
    /// format values. If not specified, uses the same format as for normal files.
    #[arg(long = "nodate")]
    nodate_file_format: Option<String>,
    /// The target file format for files that do not match the specified extensions list. If not present
    /// files that do not match the extension list are ignored, hence not moved, copied etc. See the `file_format` for an extensive description
    /// of possible format values. By using `--unknown others/{name}{.:ext}` all unknown files are moved to the subdirectory "others" relative
    /// to the target directory (specified by `--target-dir`). To exclude files from being processed at all, use the `--exclude` option.
    #[arg(long = "unknown")]
    unknown_file_format: Option<String>,
    /// Files to exclude completely from processing. Files matched by this pattern are never touched, even by the `--unknown` argument. This
    /// option could be useful to exclude files like `Thumbs.db` or `.DS_Store` from being moved to the `--unknown` folder. The `--exclude`
    /// option matches the relative file path to the respective source directory to the given string (prefixed by the os path separator). `*` may be used to indicate any number of any characters,
    /// excluding path separators. `**` may be used to indicate any number of any characters, including path separators. For example, `--exclude /abc/*/test/**/Thumbs.db`
    /// excludes any file named `Thumbs.db` in a `abc/<subdir>/test/<any subdirs>/Thumbs.db` folder structure. On Windows use backslash instead.
    /// Symbolic links are followed. A file behind a link is matched with the path under which it appears in the source directory.
    /// A pattern without a directory part matches in the source directory
    /// itself only. `--exclude /Thumbs.db` therefore excludes that file in the
    /// source directory and not in its subdirectories. Use
    /// `--exclude **/Thumbs.db` to exclude that file name at every level.
    /// The `--exclude` may be used multiple times to exclude multiple patterns. If any pattern matches, the file is excluded.
    /// The `--exclude-regex` option works the same but accepts a regular expression instead of literals with wildcards.
    /// By default, the pattern matching is ignoring case. To enable case matching set `--exclude-case`.
    #[arg(long = "exclude")]
    exclude_files: Vec<String>,
    /// Same as `--exclude` but accepts regular expressions instead of literals with wildcards. `*` and `**` wildcards do not work in the regex patterns but
    /// are interpreted as regex match the last pattern character 0 or more times. For a list of supported regex patterns, see <https://docs.rs/regex/latest/regex/#syntax>
    #[arg(long = "exclude-regex", alias = "exclude_regex")]
    exclude_files_regex: Vec<String>,
    /// When set the exclude pattern to do not ignore upper/lower case.
    #[arg(long, alias = "exclude_case")]
    exclude_case: bool,
    /// When set to any, all files are by default ignored, only files matching any pattern provided via `--include` or `--include-regex` argument
    /// are analysed. See `--exclude` for an explanation of supported patterns. To enable case matching set `--include-case`. To specify regex
    /// patterns use `--include-regex`. Note that `--exclude` will take priority over `--include`, meaning that a file matching both an exclude and an include pattern will be excluded.
    #[arg(long = "include")]
    include_files: Vec<String>,
    /// Same as `--include` but accepts regular expressions instead of literals with wildcards. `*` and `**` wildcards do not work in the regex patterns but
    /// are interpreted as regex match the last pattern character 0 or more times. For a list of supported regex patterns, see <https://docs.rs/regex/latest/regex/#syntax>
    #[arg(long = "include-regex", alias = "include_regex")]
    include_files_regex: Vec<String>,
    /// When set the include pattern to do not ignore upper/lower case.
    #[arg(long, alias = "include_case")]
    include_case: bool,
    /// The target file format for files that can be identified as bracketed photo set with different exposure levels. By using `--bracket` all
    /// files identified as bracketed are moved/renamed/copied with the specified format string instead of the default one specified by `--target-dir`.
    /// The `--bracket` argument provides the following additional format specifiers:
    /// `{bracket?group}` an increasing number, unique for each group of bracketed images,
    /// `{bracket?index}` the index of the current photo in the sequence,
    /// `{bracket?length}` the length of the bracketing sequence,
    /// `{bracket?first}`/`{bracket?last}` the name of the first/last image in the sequence.
    /// Bracketed photos sequences are detected via manufacturer-specific EXIF information.
    /// Note that using the `--bracket` option requires each file to
    /// be analyzed using the EXIF analyzer, even if the Analysis type is set to Name-only.
    /// Currently only works for Sony's cameras. Feel free to open an issue requesting support for other vendors at <https://github.com/0xCCF4/PhotoSort/issues>.
    #[arg(long = "bracket", alias = "bracketed")]
    bracketed_file_format: Option<String>,
    /// When using the `--bracket` option, this flag controls which e.g. date information is used for the file name formatting of intermediary directories.
    /// For example, with `{date}/{date}-{name}.{ext}` as `--bracket` format files of the same bracket group will be placed into different subdirectories
    /// when the date changes between shots, if using the respective date information of each file (`current` mode). Using the `first`/`last` mode
    /// changes the data source for intermediary directory formatting (except final file name) to use the date information of the first respective
    /// last image in the bracketing sequence, hence keeping files of the same bracket group together in the same subdirectory.
    #[arg(long = "bracket-fmt", alias = "bracket_fmt", default_value = "first")]
    bracketing_formatting_priority: BracketingFormattingPriority,
    /// If the file format contains a "/", indicating that the file should be placed in a subdirectory,
    /// the mkdir flag controls if the tool is allowed to create non-existing subdirectories. No folder is created in dry-run mode.
    #[arg(long, default_value = "false", alias = "mkdirs")]
    mkdir: bool,
    /// A comma separated list of file extensions to include in the analysis.
    #[arg(short, long, alias= "ext", default_value = "jpg,jpeg,png,tiff,heif,heic,avif,webp,cr2,cr3,nef,arw,raf,orf,rw2,dng", value_delimiter = ',', num_args = 0..)]
    extensions: Vec<String>,
    /// A comma separated list of file extensions of sidecar files. A sidecar stores the edits
    /// and the tags of a photo. An example is the XMP file that darktable or Lightroom writes
    /// next to a RAW file. A sidecar has no date of its own, so it is sorted together with the
    /// photo it belongs to: it gets the target directory and the target name of the photo, and
    /// the sidecar extension stays appended. Both `photo.cr2.xmp` and `photo.xmp` are recognised,
    /// and the form of the source name is kept. When the photo gets a `{dup}` number, the sidecar
    /// gets the same one. A `photo.xmp` next to `photo.cr2` and `photo.jpg` belongs to both and is
    /// sorted when both get the same target name. A sidecar is left in place when it has no photo
    /// of the same name in its directory, when its photo is not sorted, when an exclude pattern
    /// matches it, or when its target holds a different sidecar of the same photo. The list must
    /// not overlap the photo or video extension lists. Leave the list empty to turn the sidecar
    /// handling off.
    #[arg(long, alias = "sidecar_ext", alias = "sidecar_extensions", default_value = "xmp,acr,aae", value_delimiter = ',', num_args = 0..)]
    sidecar_extensions: Vec<String>,
    #[cfg(feature = "video")]
    /// A comma separated list of video extensions to include in the analysis.
    #[arg(long, alias = "video_extensions", default_value = "mp4,mov,avi", value_delimiter = ',', num_args = 0..)]
    video_extensions: Vec<String>,
    /// The time zone to assume when a file states no offset. When the file does not provide
    /// such an offset, this value is used. `local` is the local time of this computer, `utc` is
    /// UTC, and a fixed offset such as `+02:00` is the time in that offset.
    #[arg(
        long,
        alias = "time_zone",
        alias = "video-time-zone",
        alias = "video_time_zone",
        default_value = "local",
        allow_hyphen_values = true
    )]
    time_zone: TimeZone,
    /// The time zone that the file names show. `local` shows the local time of this computer, `utc`
    /// shows UTC, and a fixed offset such as `+02:00` shows the time in that offset. The date of the
    /// file is read first, then it is converted to this zone. Without this option, the value of
    /// `--time-zone` is used.
    #[arg(long, alias = "output_time_zone", allow_hyphen_values = true)]
    output_time_zone: Option<TimeZone>,
    #[cfg(not(feature = "video"))]
    /// The sorting mode, possible values are `name_then_exif`, `exif_then_name`, `only_name`, `only_exif`.
    /// Name analysis tries to extract the date from the file name, Exif analysis tries to extract the date from the EXIF data.
    #[arg(short, long, alias = "analysis_mode", default_value = "exif_then_name")]
    analysis_mode: AnalysisType,
    #[cfg(feature = "video")]
    /// The sorting mode, possible values are `name_then_metadata`, `metadata_then_name`, `only_name`, `only_metadata`.
    /// Name analysis tries to extract the date from the file name, Metadata analysis tries to extract the date from the EXIF data/video metadata.
    #[arg(
        short,
        long,
        alias = "analysis_mode",
        default_value = "metadata_then_name"
    )]
    analysis_mode: AnalysisType,
    /// The EXIF date field to use, possible values are `modify`, `creation`, `digitized`. EXIF data contains several date fields.
    /// `Modify` is the modification date, which is updated when the file is edited.
    /// `Create` is the creation date, which is usually the date when the photo was taken.
    /// `Digitize` is the digitized date, which is the date when the photo was digitized (for example, when converting a film photo to a digital image).
    /// For digital cameras, this is usually the same as the creation date.
    /// The default is `create`.
    #[arg(long = "date-field", alias = "date_field", default_value = "create")]
    exif_date_type: ExifDateType,
    /// The action mode, possible values are `move`, `copy`, `hardlink`, `relative_symlink`, `absolute_symlink`.
    /// `Move` will move the files, `Copy` will copy the files, `Hardlink` (alias: `hard`) will create hardlinks, `RelativeSymlink` (alias: `relsym`) will create relative symlinks, `AbsoluteSymlink` (alias: `abssym`) will create absolute symlinks.
    #[arg(short, long, alias = "move_mode", default_value = "move")]
    move_mode: action::ActualAction,
    /// Dry-run
    /// If set, the tool will not move any files but only print the actions it would take.
    #[arg(short = 'n', long, alias = "dry_run", default_value = "false")]
    dry_run: bool,
    /// Be verbose, if set, the tool will print more information about the actions it takes.
    #[arg(short, long, default_value = "false")]
    verbose: bool,
    /// Debug, if set, the tool will print debug information (including debug implies setting verbose).
    #[arg(short, long, default_value = "false", alias = "vv")]
    debug: bool,
    /// Logfile, if set, the tool will log its output to the specified file. Appending to the specified file if it already exists.
    #[arg(short, long = "log")]
    logfile: Option<String>,
    /// If set, suppresses the output of the tool to stdout/stderr. Only displaying error messages. Specifying a logfile at the same
    /// time will redirect the full output that would have been displayed to stdout/stderr to the logfile. Specifying `--debug` or `--verbose`
    /// plus `--quiet` without a logfile will result in an error.
    #[arg(short, long, default_value = "false")]
    quiet: bool,
    /// If set, display a progress bar while processing files.
    #[arg(short, long, default_value = "false")]
    progress: bool,
    /// If set, use multi-threading. Multi-threaded mode keeps the analysis of all files
    /// in memory for the planning step, so memory grows with the number of files. Omit
    /// this option, or use `--threads 1`, to process one file at a time with a constant
    /// amount of memory if you run out of memory, or sort smaller subset of files.
    #[arg(long)]
    threads: Option<usize>,
    /// If set, do not sort the file list before planning and do not sort the entries of a
    /// directory while scanning. This saves time on large libraries, but the result is a
    /// non-reproducible sorting: the order of the actions and the `{dup}` numbers depend on the
    /// order in which the file system returns the entries. Ignored with `--bracket`, because
    /// the bracketing detection needs the sorted order.
    #[arg(long, default_value = "false")]
    fast: bool,
}

fn setup_loggers<Q: AsRef<Path>>(
    general_log_level: LevelFilter,
    stdout_log_level: LevelFilter,
    file: Option<Q>,
    progress: Option<MultiProgress>,
    print_plan: bool,
) -> anyhow::Result<()> {
    let colors = ColoredLevelConfig::new().info(Color::Green);

    let is_plan = |meta: &log::Metadata| meta.target() == action::PLAN_TARGET;

    // We do filtering below, here jsut allow all
    let mut config = fern::Dispatch::new().level(LevelFilter::Trace);

    if let Some(file) = file {
        let log_file = fern::log_file(file)
            .map_err(|err| anyhow::anyhow!("Failed to open log file: {err:?}"))?;
        config = config.chain(
            fern::Dispatch::new()
                .filter(move |meta| {
                    if is_plan(meta) {
                        // allow dry run log lines always
                        true
                    } else {
                        // else filter by priority
                        general_log_level >= meta.level()
                    }
                })
                .format(|out, message, record| {
                    if record.target() == action::PLAN_TARGET {
                        // no prefix on dry run log lines
                        out.finish(format_args!("{message}"));
                    } else {
                        out.finish(format_args!(
                            "[{} {} {}] {}",
                            Utc::now().format("%Y-%m-%d %H:%M:%S%.3f"),
                            record.level(),
                            record.target(),
                            message
                        ));
                    }
                })
                .chain(log_file),
        );
    }

    let (max_level, log) = config
        .chain(
            fern::Dispatch::new()
                .filter(move |meta| {
                    if is_plan(meta) {
                        print_plan
                    } else {
                        stdout_log_level >= meta.level()
                    }
                })
                .format(move |out, message, record| {
                    if record.target() == action::PLAN_TARGET {
                        out.finish(format_args!("{message}"));
                    } else {
                        out.finish(format_args!(
                            "[{} {} {}] {}",
                            Utc::now().format("%Y-%m-%d %H:%M:%S%.3f"),
                            colors.color(record.level()),
                            record.target(),
                            message
                        ));
                    }
                })
                .chain(std::io::stdout()),
        )
        .into_log();

    if let Some(bar) = progress {
        LogWrapper::new(bar, log)
            .try_init()
            .expect("Failed to setup progressbar logging");

        log::set_max_level(max_level);
    } else {
        log::set_boxed_logger(log)?;
        log::set_max_level(max_level);
    }

    Ok(())
}

fn parse_regex_patterns<
    A: Iterator<Item = C>,
    B: Iterator<Item = D>,
    C: AsRef<str>,
    D: AsRef<str>,
>(
    non_regex: A,
    regex: B,
    ignore_case: bool,
    help_text: &str,
) -> Vec<Regex> {
    match build_file_patterns(non_regex, regex, ignore_case) {
        Ok(files_regexes) => {
            if !files_regexes.is_empty() {
                trace!("{help_text} files regexes:");
                for regex in &files_regexes {
                    trace!(" - {}", regex.as_str());
                }
            }
            files_regexes
        }
        Err(err) => {
            eprintln!("Error: {help_text} pattern: {err}");
            std::process::exit(exitcode::CONFIG);
        }
    }
}

fn build_manpage(path: &Path) -> anyhow::Result<()> {
    let man = clap_mangen::Man::new(Arguments::command());
    let mut buffer: Vec<u8> = Vec::new();
    man.render(&mut buffer)?;

    std::fs::write(path.join("photo-sort.1"), buffer)?;

    Ok(())
}

fn build_completions(shell: &str) -> anyhow::Result<()> {
    fn print_completions<G: Generator>(generator: G, cmd: &mut Command) {
        generate(
            generator,
            cmd,
            cmd.get_name().to_string(),
            &mut io::stdout(),
        );
    }

    let generator = Shell::from_str(shell).map_err(|_| {
        anyhow::anyhow!("The shell {shell} is not supported for completion generation")
    })?;
    let mut cmd = Arguments::command();
    eprintln!("Generating completion file for {generator}...");
    print_completions(generator, &mut cmd);

    Ok(())
}

#[allow(clippy::too_many_lines)]
pub fn main() {
    let mut build_abort = false;
    if let Ok(var) = std::env::var("BUILD_MANPAGE") {
        if let Err(err) = build_manpage(&PathBuf::from(var)) {
            eprintln!("Error building manpage: {err:?}");
            std::process::exit(exitcode::IOERR);
        }
        build_abort = true;
    }
    if let Ok(var) = std::env::var("BUILD_SHELL") {
        if let Err(err) = build_completions(var.as_str()) {
            eprintln!("Error building shell completions: {err:?}");
            std::process::exit(exitcode::IOERR);
        }
        build_abort = true;
    }
    if build_abort {
        return;
    }

    let args = Arguments::parse();

    let log_level_general = {
        let mut log_level = LevelFilter::Warn;
        if args.verbose {
            log_level = LevelFilter::Info;
        }
        if args.debug {
            log_level = LevelFilter::Trace;
        }

        if args.quiet && args.logfile.is_none() {
            if args.debug || args.verbose {
                eprintln!("Error: Cannot use --debug/--verbose with --quiet. Maybe you wanted to specify a --logfile to log the full output to, while suppressing the STDOUT/STDERR output?");
                std::process::exit(exitcode::CONFIG);
            }

            log_level = LevelFilter::Error;
        }

        log_level
    };

    let console_log_level = if args.quiet {
        LevelFilter::Error
    } else {
        log_level_general
    };

    let multi = MultiProgress::new();
    let multi_clone = args.progress.then_some(multi.clone());

    if let Err(e) = setup_loggers(
        log_level_general,
        console_log_level,
        args.logfile,
        multi_clone,
        !args.quiet,
    ) {
        eprintln!("Error starting application: {e:?}");
        std::process::exit(exitcode::CONFIG);
    }

    debug!("Initializing program");

    debug!("Video features enabled: {}", cfg!(feature = "video"));

    let excluded_files_regexes = parse_regex_patterns(
        args.exclude_files.into_iter(),
        args.exclude_files_regex.into_iter(),
        !args.exclude_case,
        "exclude",
    );
    let included_files_regexes = parse_regex_patterns(
        args.include_files.into_iter(),
        args.include_files_regex.into_iter(),
        !args.include_case,
        "include",
    );

    let bracket_mode = args.bracketed_file_format.is_some();
    let result = Analyzer::new(photo_sort::AnalyzerSettings {
        analysis_type: args.analysis_mode,
        exif_date_type: args.exif_date_type,
        source_dirs: args.source_dir.iter().map(PathBuf::from).collect(),
        target_dir: PathBuf::from(args.target_dir.as_str()),
        recursive_source: args.recursive,
        fast: args.fast,
        dont_follow_symlinked_dirs: args.dont_follow_symlinks || args.dont_follow_symlinked_dirs,
        dont_follow_symlinked_files: args.dont_follow_symlinks || args.dont_follow_symlinked_files,
        file_format: args.file_format.clone(),
        nodate_file_format: args.nodate_file_format.unwrap_or(args.file_format.clone()),
        unknown_file_format: args.unknown_file_format,
        bracketed_file_format: args.bracketed_file_format,
        date_format: args.date_format.clone(),
        extensions: args.extensions.clone(),
        sidecar_extensions: args.sidecar_extensions.clone(),
        mkdir: args.mkdir,
        action_type: if args.dry_run {
            action::ActionMode::DryRun(args.move_mode)
        } else {
            action::ActionMode::Execute(args.move_mode)
        },
        time_zone: args.time_zone,
        output_time_zone: args.output_time_zone.unwrap_or(args.time_zone),
        #[cfg(feature = "video")]
        video_extensions: args.video_extensions.clone(),
        excluded_files: excluded_files_regexes,
        included_files: included_files_regexes,
        bracketing_formatting: args.bracketing_formatting_priority,
    });
    let mut analyzer = match result {
        Ok(a) => {
            debug!("Program initialized");
            a
        }
        Err(e) => {
            eprintln!("{e:?}");
            std::process::exit(exitcode::CONFIG);
        }
    };

    // add file name -> date parsers
    analyzer.add_transformer(photo_sort::analysis::filename2date::NaiveFileNameParser::default());

    // add date -> file name formatters
    analyzer.add_formatter(photo_sort::analysis::name_formatters::FormatName::default());
    analyzer.add_formatter(photo_sort::analysis::name_formatters::FormatDuplicate::default());
    analyzer.add_formatter(photo_sort::analysis::name_formatters::FormatDate::default());
    analyzer.add_formatter(photo_sort::analysis::name_formatters::FormatFileType::default());
    analyzer.add_formatter(photo_sort::analysis::name_formatters::FormatExtension::default());
    analyzer.add_formatter(photo_sort::analysis::name_formatters::BracketedFormat::default());
    analyzer.add_formatter(photo_sort::analysis::name_formatters::FormatOriginalName::default());
    analyzer
        .add_formatter(photo_sort::analysis::name_formatters::FormatOriginalFileName::default());

    debug!("Running program");

    let mut files = Vec::new();
    let mut visited_paths = HashSet::new();

    for source_dir in &analyzer.settings.source_dirs {
        info!("Processing source folder: {}", source_dir.display());
        let result = analyzer.find_files_in_source(
            source_dir.clone(),
            analyzer.settings.recursive_source,
            &mut visited_paths,
            &mut files,
        );
        if let Err(err) = result {
            error!("Error processing folder: {err}");
        }
    }

    debug!("Found {} files in source folders", files.len());
    if analyzer.settings.sorted_order() {
        files.sort_by(|a, b| a.path.cmp(&b.path));
        trace!("Sorting finished.");
    }

    let threads = args
        .threads
        .map(|v| v.max(1))
        .filter(|threads| *threads > 1);

    let bar = args.progress.then(|| {
        let bar = ProgressBar::new(
            files
                .iter()
                .map(|unit| 1 + unit.sidecars.len() as u64)
                .sum(),
        );
        bar.set_style(
            ProgressStyle::with_template(
                "{spinner:.green} [{elapsed_precise}] [{wide_bar:.green/grey}] {pos}/{len} ({eta})",
            )
            .unwrap()
            .progress_chars("=>-"),
        );
        multi.add(bar.clone());
        bar
    });

    // The files that reach the analysis, with the bracketing information that
    // was derived for them. The bracketing runs before the analysis because a
    // bracketed photo set changes the target name of every file in the set.
    let mut queue: Vec<(SourceFile, Option<BracketInfo<'static>>)> = Vec::new();

    let files_len = files.len();
    let mut bracketed_queue = VecDeque::<(SourceFile, BracketEXIFInformation)>::new();
    let mut bracket_indices_used = std::collections::HashSet::new();
    let mut bracket_group_index = 1;

    // In multi-threaded mode the analysis and the actions report their own
    // progress, so the scan does not advance the bar.
    let scan_bar = if threads.is_none() {
        bar.as_ref()
    } else {
        None
    };

    for (i, unit) in files.into_iter().enumerate() {
        if let Some(bar) = &bar {
            bar.set_message(format!("{}", unit.path.display()));
        }

        #[allow(clippy::unnecessary_debug_formatting)]
        if bracket_mode {
            let photo_file = match is_photo_extension(&unit.path, &analyzer) {
                Ok(is_video) => is_video,
                Err(e) => {
                    eprintln!("The file {:?} has an invalid file extension which can not be represented as a UTF-8 string. Error: {e}", unit.path);
                    std::process::exit(exitcode::IOERR);
                }
            };
            if !photo_file {
                trace!(
                    "File {:?} is not detected as a photo file, skipping bracketing analysis",
                    unit.path
                );
            }
            match photo_file
                .then(|| get_bracketing_info(&unit.path))
                .transpose()
                .map(Option::flatten)
            {
                Ok(Some(info)) => {
                    trace!(
                        "File {:?} is detected as a bracketed photo with index {} in its sequence",
                        unit.path,
                        info.index
                    );
                    let drain = if let Some(last) = bracketed_queue.back() {
                        if last.0.path.parent() != unit.path.parent() {
                            trace!("Detected end of bracket sequence: parent path mismatch");
                            true
                        } else if bracket_indices_used.contains(&info.index) {
                            trace!(
                                "Detected end of bracket sequence: index already seen {} ({:?})",
                                info.index,
                                bracket_indices_used
                            );
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if drain {
                        drain_bracketed_queue(
                            &mut bracketed_queue,
                            &mut bracket_indices_used,
                            &analyzer,
                            &mut queue,
                            scan_bar,
                            i,
                            &mut bracket_group_index,
                        );
                    }

                    bracket_indices_used.insert(info.index);
                    bracketed_queue.push_back((unit, info));
                }
                Ok(None) => {
                    if !bracketed_queue.is_empty() {
                        trace!("Detected end of bracket sequence: non-bracketed file");
                        drain_bracketed_queue(
                            &mut bracketed_queue,
                            &mut bracket_indices_used,
                            &analyzer,
                            &mut queue,
                            scan_bar,
                            i,
                            &mut bracket_group_index,
                        );
                    }

                    queue.push((unit, None));
                }
                Err(e) => {
                    error!("Error processing file {}: {e}", unit.path.display());

                    queue.push((unit, None));
                }
            }
        } else {
            queue.push((unit, None));
        }

        if let Some(bar) = scan_bar {
            bar.set_position(i.saturating_sub(bracketed_queue.len()) as u64);
        }
    }

    if !bracketed_queue.is_empty() {
        trace!("Detected end of bracket sequence: processing end");
        drain_bracketed_queue(
            &mut bracketed_queue,
            &mut bracket_indices_used,
            &analyzer,
            &mut queue,
            scan_bar,
            files_len,
            &mut bracket_group_index,
        );
    }

    match threads {
        Some(threads) => run_batch(analyzer, queue, threads, bar.as_ref()),
        None => run_streaming(&analyzer, &queue, bar.as_ref()),
    }
    if let Some(bar) = &bar {
        bar.finish_with_message("Finished processing files");
    }

    debug!("Finished execution");
    std::process::exit(exitcode::OK);
}

/// Analyses and executes one file at a time. Memory stays low, but only one core
/// is used.
fn run_streaming(
    analyzer: &Analyzer,
    queue: &[(SourceFile, Option<BracketInfo<'static>>)],
    bar: Option<&ProgressBar>,
) {
    let mut shared = SharedSidecars::default();
    let mut position = 0;
    for (unit, bracket_info) in queue {
        let result = analyzer.run_file(unit, bracket_info, &mut shared);
        if let Err(err) = result {
            error!("Error processing file: {err}");
        }

        position += 1 + unit.sidecars.len() as u64;
        if let Some(bar) = bar {
            bar.set_position(position);
        }
    }

    for (sidecar, reason) in shared.unsorted() {
        warn!("Sidecar {} was not sorted: {reason}", sidecar.display());
    }
}

/// Analyses in parallel, plans the whole batch in one thread, then executes in
/// parallel.
///
/// The plan holds the analysis of every file, so memory grows with the number of
/// files. The advantage is that no file is written while the target names are
/// computed, which keeps the de-duplication independent of the timing.
fn run_batch(
    analyzer: Analyzer,
    queue: Vec<(SourceFile, Option<BracketInfo<'static>>)>,
    threads: usize,
    bar: Option<&ProgressBar>,
) {
    let analyzer = Arc::new(analyzer);
    let pool = ThreadPool::new(threads);
    let total = queue.len();

    if let Some(bar) = bar {
        bar.set_length(total as u64);
        bar.set_position(0);
        bar.set_message("Analyzing");
    }

    // Phase 1: analysis.
    let (sender, receiver) = channel();
    for (index, (unit, bracket)) in queue.into_iter().enumerate() {
        let sender = sender.clone();
        let analyzer = analyzer.clone();
        pool.execute(move || {
            let result = analyzer.analyze_context(&unit.path);
            if sender.send((index, unit, bracket, result)).is_err() {
                error!("Failed to send the analysis result to the planning thread");
            }
        });
    }
    drop(sender);

    let mut analyzed: Vec<Option<AnalyzedFile>> = (0..total).map(|_| None).collect();

    for (index, unit, bracket, result) in receiver.iter() {
        match result {
            Ok(Some(info)) => {
                analyzed[index] = Some(AnalyzedFile {
                    unit,
                    info,
                    bracket,
                });
            }
            Ok(None) => {
                trace!("File {} was skipped", unit.path.display());
                unit.report_unplanned_sidecars("the photo was skipped");
            }
            Err(err) => {
                error!("Error analyzing file {}: {err}", unit.path.display());
                unit.report_unplanned_sidecars("the analysis of the photo failed");
            }
        }

        if let Some(bar) = bar {
            bar.inc(1);
        }
    }

    // Phase 2: planning. A sorted order gives stable {dup} numbers, so it is
    // skipped only when the user asks for speed with --fast.
    let mut analyzed: Vec<_> = analyzed.into_iter().flatten().collect();
    if analyzer.settings.sorted_order() {
        analyzed.sort_by(|a, b| a.unit.path.cmp(&b.unit.path));
        trace!("Sorted {} analysed files before planning", analyzed.len());
    }

    let plan = Planner::batch(analyzer.as_ref()).plan(analyzed);

    for (source, err) in &plan.errors {
        error!("Error processing file {}: {err}", source.display());
    }

    // Phase 3: execution.
    if let Some(bar) = bar {
        bar.set_position(0);
        bar.set_length(plan.entries().len() as u64);
        bar.set_message("Writing");
    }

    // A photo and its sidecars form one job, so a sidecar is executed only
    // after its photo succeeded.
    let (done_sender, done_receiver) = channel();
    for unit in plan.units {
        let done_sender = done_sender.clone();
        let analyzer = analyzer.clone();
        pool.execute(move || {
            if let Err(err) = analyzer.execute_unit(&unit) {
                error!(
                    "Error processing file {}: {err}",
                    unit.entries[0].source.display()
                );
            }
            let _ = done_sender.send(unit.entries.len() as u64);
        });
    }
    drop(done_sender);

    for done in done_receiver.iter() {
        if let Some(bar) = bar {
            bar.inc(done);
        }
    }
}

#[allow(clippy::similar_names)]
fn drain_bracketed_queue(
    queue: &mut VecDeque<(SourceFile, BracketEXIFInformation)>,
    index_list: &mut std::collections::HashSet<u32>,
    analyzer: &Analyzer,
    output: &mut Vec<(SourceFile, Option<BracketInfo<'static>>)>,
    bar: Option<&ProgressBar>,
    target_progress: usize,
    group_index: &mut usize,
) {
    index_list.clear();
    if queue.is_empty() {
        return;
    }

    let mut list = Vec::with_capacity(queue.len());
    while let Some((unit, info)) = queue.pop_front() {
        list.push((unit, info));
    }
    list.sort_by_key(|a| a.1.index);

    let first = list.first().unwrap();
    let last = list.last().unwrap();
    let sequence_length = list.len();

    let analysis_first = match analyzer.analyze_context(&first.0.path) {
        Ok(Some(analysis)) => Some(Arc::new(analysis)),
        Ok(None) => None,
        Err(err) => {
            warn!(
                "Error analyzing first file of bracketing sequence {}: {err}",
                last.0.path.display()
            );
            None
        }
    };
    let analysis_last = match analyzer.analyze_context(&last.0.path) {
        Ok(Some(analysis)) => Some(Arc::new(analysis)),
        Ok(None) => None,
        Err(err) => {
            warn!(
                "Error analyzing last file of bracketing sequence {}: {err}",
                last.0.path.display()
            );
            None
        }
    };

    let info = BracketInfo {
        first: first.0.path.clone(),
        last: last.0.path.clone(),
        sequence_number: 0,
        sequence_length,
        group_index: *group_index,
        analysis_first,
        analysis_last,
    };
    *group_index += 1;

    for (i, unit) in list.iter().enumerate() {
        let mut info = info.clone();
        info.sequence_number = unit.1.index;
        output.push((unit.0.clone(), Some(info)));

        if let Some(bar) = bar {
            bar.set_position(target_progress.saturating_sub(list.len() - 1 - i) as u64);
        }
    }
}

fn is_photo_extension<P: AsRef<Path>>(path: P, analyzer: &Analyzer) -> anyhow::Result<bool> {
    analyzer.is_valid_photo_extension(path.as_ref().extension())
}

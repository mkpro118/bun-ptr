//! This module is responsible for parsing command-line arguments.
//!
//! The core challenge is to differentiate between flags meant for `bun test`
//! and positional arguments (pathspecs). This module achieves this dynamically
//! by first executing `bun test --help` to learn about `bun`'s supported flags.
//!
//! The main entry point is `parse_flags`, which orchestrates this process and
//! returns a `Flags` struct containing the separated arguments.

use std::collections::HashSet;
use std::process::{Command, Output, Stdio};

const COMMA: char = ',';
const EQUALS: char = '=';
const HYPHEN: char = '-';
const PERIOD: char = '.';

/// The token in a flag's description that indicates a default value is
/// specified.
const DEFAULT_VALUE_INDICATOR: &str = "default";
/// The offset from the `DEFAULT_VALUE_INDICATOR` token to find the actual
/// default value.
const DEFAULT_VALUE_OFFSET_FROM_INDICATOR: usize = 2;
/// The header string that precedes the list of flags in `bun test --help`
/// output.
const FLAGS_HEADER: &str = "Flags:";
/// The token in a flag's description that indicates it accepts a numeric value.
const NUMERIC_INDICATOR: &str = "<NUMBER>";
/// The suffix on a flag (e.g., `--timeout=<val>`) that indicates it takes a
/// value.
const VALUE_INDICATOR: &str = "=<val>";

/// A macro to define the `FlagType` enum and the `BunTestFlags` struct.
///
/// This reduces boilerplate for creating the data structures that categorize
/// and store the names of flags learned from the `bun test --help` output.
macro_rules! define_flags {
    ( $( ( $variant_doc:literal, $Variant:ident, $field_doc:literal, $field:ident ) ),+ $(,)? ) => {
        /// Represents the different categories of flags that `bun test` accepts.
        #[derive(Debug, PartialEq)]
        enum FlagType {
            $(
                #[doc = $variant_doc]
                $Variant
            ),+
        }

        /// A container for all the flag names supported by `bun test`, categorized by type.
        ///
        /// This struct is populated by parsing the `bun test --help` output.
        pub struct BunTestFlags {
            $(
                #[doc = $field_doc]
                pub $field: HashSet<String>,
            )+
        }
    }
}

// Defines `FlagType` enum and `BunTestFlags` struct with the specified categories.
define_flags! {
    (
        "A boolean flag that does not take a value (e.g., `--coverage`).",
        Boolean,
        "A set of all known boolean flag names (e.g., `\"--coverage\"`, `\"-u\"`).",
        boolean
    ),
    (
        "A flag that takes a simple numeric value (e.g., `--rerun-each`).",
        Numeric,
        "A set of all known numeric flag names.",
        numeric
    ),
    (
        "A numeric flag that has a default value, which may be optional (e.g., `--bail`).",
        NumericPreset,
        "A set of all known numeric preset flag names.",
        numeric_preset
    ),
    (
        "A flag that takes a string value (e.g., `--reporter`).",
        Text,
        "A set of all known text/string flag names.",
        string
    ),
}

/// Holds the results of parsing the command-line arguments.
#[derive(Debug)]
pub struct Flags {
    /// Arguments identified as flags to be passed to `bun test`.
    pub bun_test_flags: Vec<String>,
    /// Arguments identified as positional pathspecs for test files.
    pub pathspecs: Vec<String>,
}

/// Parses command-line arguments into `bun test` flags and pathspecs.
///
/// This is the main entry point for the module. It orchestrates the process of:
/// 1. Getting the `bun test --help` output.
/// 2. Parsing the help output to learn the valid `bun test` flags.
/// 3. Discriminating the user-provided arguments into flags and pathspecs.
///
/// # Arguments
///
/// * `args`: An iterator over the command-line arguments.
///
/// # Returns
///
/// A `Result` containing the parsed `Flags` struct on success, or an
/// `io::Error` if the `bun test --help` command fails.
pub fn parse_flags(
    args: impl Iterator<Item = String>,
) -> Result<Flags, std::io::Error> {
    let bun_help_output = get_bun_help_output()?;
    let bun_test_cli_flags = parse_bun_test_help(&bun_help_output);
    Ok(discriminate_flags_and_pathspecs(&bun_test_cli_flags, args))
}

/// Executes `bun test --help` and captures its output.
fn get_bun_help_output() -> Result<String, std::io::Error> {
    let Output {
        status,
        stdout,
        stderr,
    } = Command::new("bun")
        .stdin(Stdio::null()) // we will not send any input
        .arg("test")
        .arg("--help")
        .output()?;

    if status.success() {
        Ok(String::from_utf8_lossy(&stdout).into_owned())
    } else {
        Err(std::io::Error::other(format!(
            "Failed to get bun help: `bun test --help` exited
                  with {}\nstderr: {}",
            status,
            String::from_utf8_lossy(&stderr)
        )))
    }
}

/// Parses the output of `bun test --help` into a `BunTestFlags` struct.
///
/// It finds the "Flags:" section and processes each line to categorize every
/// flag.
fn parse_bun_test_help(help_str: &str) -> BunTestFlags {
    use FlagType::{Boolean, Numeric, NumericPreset, Text};

    let lines = help_str.lines();
    lines
        .skip_while(|line| !line.contains(FLAGS_HEADER))
        .take_while(|line| !line.is_empty())
        .fold(
            BunTestFlags {
                boolean: HashSet::default(),
                numeric: HashSet::default(),
                numeric_preset: HashSet::default(),
                string: HashSet::default(),
            },
            |mut acc, line| {
                let (options, flag_type) = parse_help_flag_line(line);

                match flag_type {
                    Boolean => acc.boolean.extend(options),
                    Numeric => acc.numeric.extend(options),
                    NumericPreset => acc.numeric_preset.extend(options),
                    Text => acc.string.extend(options),
                }
                acc
            },
        )
}

/// Parses a single line from the `bun test --help` flags section.
///
/// # Arguments
///
/// * `flag_line`: A string slice representing one line of flag help text.
///
/// # Returns
///
/// A tuple containing a vector of flag aliases (e.g., `["-u",
/// "--update-snapshots"]`) and the inferred `FlagType`.
fn parse_help_flag_line(flag_line: &str) -> (Vec<String>, FlagType) {
    let mut split = flag_line.split_whitespace().peekable();

    let mut options: Vec<String> = vec![];
    let mut option_type = FlagType::Boolean;

    while let Some(token) = split.next_if(|token| token.starts_with(HYPHEN)) {
        let token = token.trim_end_matches(COMMA);
        if let Some(option) = token.strip_suffix(VALUE_INDICATOR) {
            // Default to text value, we will infer further from the description
            option_type = FlagType::Text;
            options.push(option.to_owned());
        } else {
            options.push(token.to_owned());
        }
    }

    let flag_description = split.collect::<Vec<_>>().join(" ");
    if flag_description.contains(NUMERIC_INDICATOR) {
        option_type = FlagType::Numeric;
    }

    if !matches!(option_type, FlagType::Boolean)
        && let Some(option_type_with_default_info) =
            infer_flag_type_from_description(&flag_description)
    {
        option_type = option_type_with_default_info;
    }

    (options, option_type)
}

/// Infers a flag's type by analyzing its description for a default value.
///
/// If a default value is found and can be parsed as a number, the flag is
/// inferred to be `NumericPreset`. Otherwise, it's considered `Text`.
fn infer_flag_type_from_description(
    flag_description: &str,
) -> Option<FlagType> {
    flag_description
        .to_lowercase()
        .split_whitespace()
        .skip_while(|token| !token.starts_with(DEFAULT_VALUE_INDICATOR))
        .nth(DEFAULT_VALUE_OFFSET_FROM_INDICATOR)
        .map(|default_value| {
            default_value
                .trim_end_matches(PERIOD)
                .parse::<i32>()
                // if the default value is parseable as a number,
                // expect numeric inputs.
                .map_or(FlagType::Text, |_| FlagType::NumericPreset)
        })
}

/// Separates a list of command-line arguments into `bun test` flags and
/// pathspecs.
///
/// This function iterates through the arguments, using the pre-parsed
/// `bun_test_flags` to determine if an argument is a flag or a pathspec. It
/// maintains a state to handle flags that take the next argument as their value
/// (e.g., `--seed 123`).
fn discriminate_flags_and_pathspecs(
    bun_test_flags: &BunTestFlags,
    args: impl Iterator<Item = String>,
) -> Flags {
    args.fold(
        (
            Flags {
                bun_test_flags: vec![],
                pathspecs: vec![],
            },
            None::<FlagType>, /* Initial state: no active flag expecting a
                               * value. */
        ),
        |(mut acc, active_flag), arg| {
            use FlagType::{Boolean, Numeric, NumericPreset, Text};
            let next_active_flag = match active_flag {
                // A flag was active from the previous argument; check if the
                // current arg is its value.
                Some(flag_type) => {
                    let is_value = match flag_type {
                        Numeric | Text => true,
                        NumericPreset => arg.parse::<i32>().is_ok(),
                        // This case is unreachable if `process_arg` is correct,
                        // but is included for exhaustiveness.
                        Boolean => false,
                    };

                    if is_value {
                        acc.bun_test_flags.push(arg);
                        None // Value consumed, so no active flag for the next iteration.
                    } else {
                        // Not a value, so process this `arg` as a new
                        // standalone item.
                        process_arg(&mut acc, bun_test_flags, arg)
                    }
                }
                // No active flag, so process this `arg` as a new standalone
                // item.
                None => process_arg(&mut acc, bun_test_flags, arg),
            };
            (acc, next_active_flag)
        },
    )
    .0
}

/// A helper for `discriminate_flags_and_pathspecs` to process a single
/// argument.
///
/// It classifies the arg as a flag or pathspec, updates the accumulator, and
/// returns the flag type if the *next* argument is expected to be its value.
fn process_arg(
    acc: &mut Flags,
    bun_test_flags: &BunTestFlags,
    arg: String,
) -> Option<FlagType> {
    use FlagType::Boolean;
    if let Some((key, _)) = arg.split_once(EQUALS) {
        if is_bun_flag(bun_test_flags, key).is_some() {
            acc.bun_test_flags.push(arg);
        }
        // A flag with `=` never expects the next arg to be a value.
        else {
            acc.pathspecs.push(arg);
        }
        None
    } else if let Some(flag_type) = is_bun_flag(bun_test_flags, &arg) {
        acc.bun_test_flags.push(arg);
        // Boolean flags don't take values. Other flags activate the state
        // to check if the next argument is their value.
        if matches!(flag_type, Boolean) { None } else { Some(flag_type) }
    } else {
        acc.pathspecs.push(arg);
        None
    }
}

/// Checks if a given argument string is a known `bun test` flag.
///
/// # Returns
///
/// `Some(FlagType)` if the argument is a known flag, otherwise `None`.
fn is_bun_flag(bun_flags: &BunTestFlags, arg: &str) -> Option<FlagType> {
    use FlagType::{Boolean, Numeric, NumericPreset, Text};
    macro_rules! is_flag_of_type {
        ($source:ident, $flag_type:ident) => {
            if $source.contains(arg) {
                return Some($flag_type);
            }
        };
    }

    // using the pattern binding here ensures futures types are handled
    let BunTestFlags {
        boolean,
        numeric,
        numeric_preset,
        string,
    } = bun_flags;

    is_flag_of_type!(boolean, Boolean);
    is_flag_of_type!(numeric, Numeric);
    is_flag_of_type!(numeric_preset, NumericPreset);
    is_flag_of_type!(string, Text);

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    const BUN_VERSION_FOR_TEST_DATA: &str = "v1.2.23";

    #[test]
    #[should_panic(expected = "v1.2.23")]
    fn bun_version_for_test_data() {
        unimplemented!("{BUN_VERSION_FOR_TEST_DATA}");
    }

    #[rustfmt::skip]
    const BUN_TEST_HELP_ON_BUN_V1_2_23: &str =
r#"Usage: bun test [flags] [<patterns>]
  Run all matching test files and print the results to stdout

Flags:
      --timeout=<val>              Set the per-test timeout in milliseconds, default is 5000.
  -u, --update-snapshots           Update snapshot files
      --rerun-each=<val>           Re-run each test file <NUMBER> times, helps catch certain bugs
      --todo                       Include tests that are marked with "test.todo()"
      --concurrent                 Treat all tests as `test.concurrent()` tests
      --randomize                  Run tests in random order
      --seed=<val>                 Set the random seed for test randomization
      --coverage                   Generate a coverage profile
      --coverage-reporter=<val>    Report coverage in 'text' and/or 'lcov'. Defaults to 'text'.
      --coverage-dir=<val>         Directory for coverage files. Defaults to 'coverage'.
      --bail=<val>                 Exit the test suite after <NUMBER> failures. If you do not specify a number, it defaults to 1.
  -t, --test-name-pattern=<val>    Run only tests with a name that matches the given regex.
      --reporter=<val>             Test output reporter format. Available: 'junit' (requires --reporter-outfile). Default: console output.
      --reporter-outfile=<val>     Output file path for the reporter format (required with --reporter).
      --max-concurrency=<val>      Maximum number of concurrent tests to execute at once. Default is 20.

Examples:
  Run all test files
  bun test

  Run all test files with "foo" or "bar" in the file name
  bun test foo bar

  Run all test files, only including tests whose names includes "baz"
  bun test --test-name-pattern baz

Full documentation is available at https://bun.com/docs/cli/test"#;

    // [!] The `--seed` flag is a special case.
    // It accepts a numeric value, but we cannot easily infer that from the
    // `bun test --help` output.
    // However, it does not have a preset/default value, so we can always
    // assume that the next token is a value for the --seed flag.
    #[rustfmt::skip]
    const KNOWN_FLAGS: [(FlagType, [&str; 2]); 15] = [
/*  0 */   (FlagType::NumericPreset, ["--timeout=<val>"              , "Set the per-test timeout in milliseconds, default is 5000."]),
/*  1 */   (FlagType::Boolean      , ["-u, --update-snapshots"       , "Update snapshot files"]),
/*  2 */   (FlagType::Numeric      , ["--rerun-each=<val>"           , "Re-run each test file <NUMBER> times, helps catch certain bugs"]),
/*  3 */   (FlagType::Boolean      , ["--todo"                       , "Include tests that are marked with \"test.todo()\""]),
/*  4 */   (FlagType::Boolean      , ["--concurrent"                 , "Treat all tests as `test.concurrent()` tests"]),
/*  5 */   (FlagType::Boolean      , ["--randomize"                  , "Run tests in random order"]),
/*  6 */   (FlagType::Text /*[!]*/ , ["--seed=<val>"                 , "Set the random seed for test randomization"]),
/*  7 */   (FlagType::Boolean      , ["--coverage"                   , "Generate a coverage profile"]),
/*  8 */   (FlagType::Text         , ["--coverage-reporter=<val>"    , "Report coverage in 'text' and/or 'lcov'. Defaults to 'text'."]),
/*  9 */   (FlagType::Text         , ["--coverage-dir=<val>"         , "Directory for coverage files. Defaults to 'coverage'."]),
/* 10 */   (FlagType::NumericPreset, ["--bail=<val>"                 ,  "Exit the test suite after <NUMBER> failures. If you do not specify a number, it defaults to 1."]),
/* 11 */   (FlagType::Text         , ["-t, --test-name-pattern=<val>", "Run only tests with a name that matches the given regex."]),
/* 12 */   (FlagType::Text         , ["--reporter=<val>"             , "Test output reporter format. Available: 'junit' (requires --reporter-outfile). Default: console output."]),
/* 13 */   (FlagType::Text         , ["--reporter-outfile=<val>"     , "Output file path for the reporter format (required with --reporter)."]),
/* 14 */   (FlagType::NumericPreset, ["--max-concurrency=<val>"      , "Maximum number of concurrent tests to execute at once. Default is 20."]),
    ];

    #[inline]
    const fn is_known_inferrable_type_flag_index(idx: usize) -> bool {
        matches!(idx, 0 | 8 | 9 | 10 | 12 | 14)
    }

    #[inline]
    fn split_flags(flags: &str) -> impl Iterator<Item = String> {
        flags.split_whitespace().map(|token| {
            token
                .trim_end_matches(COMMA)
                .trim_end_matches(VALUE_INDICATOR)
                .to_owned()
        })
    }

    macro_rules! get_known_flags_for_type {
        ($flag_type:ident) => {
            KNOWN_FLAGS
                .into_iter()
                .filter(|(flag_type, _)| matches!(flag_type, $flag_type))
                .collect()
        };
    }

    macro_rules! flag_names_only {
        ($flags_iter:expr) => {
            $flags_iter.fold(vec![], |mut acc, (_, [flags, _])| {
                acc.extend(split_flags(flags));
                acc
            })
        };
    }

    macro_rules! make_get_known_flags_fn {
        ($func_name:ident, $flag_type:ident) => {
            fn $func_name() -> Vec<(FlagType, [&'static str; 2])> {
                use FlagType::*;
                get_known_flags_for_type!($flag_type)
            }
        };
    }

    make_get_known_flags_fn!(get_known_boolean_flags, Boolean);
    make_get_known_flags_fn!(get_known_numeric_flags, Numeric);
    make_get_known_flags_fn!(
        get_known_numeric_with_default_flags,
        NumericPreset
    );
    make_get_known_flags_fn!(get_known_text_flags, Text);

    #[test]
    fn infer_flag_type_from_description_parses() {
        for test_case in KNOWN_FLAGS
            .iter()
            .enumerate()
            .filter(|&(index, _)| is_known_inferrable_type_flag_index(index))
        {
            let (_, (expected, [_, description])) = test_case;

            let actual = infer_flag_type_from_description(description)
                .expect("Should have an inferred value for valid test case");

            // `expected` is a borrow
            assert_eq!(*expected, actual, "Should parse: \"{description}\"");
        }
    }

    #[test]
    fn infer_flag_type_from_description_rejects() {
        for test_case in KNOWN_FLAGS
            .iter()
            .enumerate()
            .filter(|&(index, _)| !is_known_inferrable_type_flag_index(index))
        {
            let (_, (_, [_, description])) = test_case;
            let actual = infer_flag_type_from_description(description);
            assert!(actual.is_none(), "Should not parse: \"{description}\"");
        }

        macro_rules! test_inferred_type_rejects {
            ($string:literal) => {{
                assert!(infer_flag_type_from_description($string).is_none());
            }};
        }

        test_inferred_type_rejects!(
            "Re-run each test file <NUMBER> times, helps catch certain bugs"
        );
        test_inferred_type_rejects!(
            "Set the random seed for test randomization"
        );
        test_inferred_type_rejects!(
            "Run only tests with a name that matches the given regex."
        );
        test_inferred_type_rejects!(
            "Output file path for the reporter format (required with --reporter)."
        );
    }

    #[test]
    fn parse_help_flag_line_on_known_flags() {
        macro_rules! test_parse_flag_line_on {
            ($source:ident) => {
                for (known_flag_type, [flags, description]) in $source() {
                    let line = format!("  {flags}    {description}");
                    let (parsed_flags, parsed_flag_type) =
                        parse_help_flag_line(&line);

                    assert_eq!(
                        known_flag_type,
                        parsed_flag_type,
                        "source: {:?}\n\
                        line: {line:?}\n\
                        parsed flags: {parsed_flags:?}",
                        stringify!($source),
                    );

                    for known_flag in split_flags(flags) {
                        assert!(
                            parsed_flags.contains(&known_flag),
                            "source: {:?}\n\
                            known flags: {:?}\n\
                            missing known flag: {known_flag:?}\n\
                            all parsed flags: {parsed_flags:?}",
                            stringify!($source),
                            split_flags(flags).collect::<String>(),
                        );
                    }
                }
            };
        }

        test_parse_flag_line_on!(get_known_boolean_flags);
        test_parse_flag_line_on!(get_known_numeric_flags);
        test_parse_flag_line_on!(get_known_numeric_with_default_flags);
        test_parse_flag_line_on!(get_known_text_flags);
    }

    #[test]
    fn discriminate_flags_and_pathspecs_works() {
        let bun_test_flags = parse_bun_test_help(BUN_TEST_HELP_ON_BUN_V1_2_23);

        macro_rules! run_case {
            ($args:expr, $expected_flags:expr, $expected_pathspecs:expr) => {{
                let args_iter = $args.iter().map(|s| s.to_string());

                let result = discriminate_flags_and_pathspecs(
                    &bun_test_flags,
                    args_iter,
                );

                let expected_flags_as_string = $expected_flags
                    .iter()
                    .map(|s| s.to_string())
                    .collect::<Vec<_>>();

                let expected_pathspecs_as_string = $expected_pathspecs
                    .iter()
                    .map(|s| s.to_string())
                    .collect::<Vec<_>>();

                assert_eq!(
                    expected_flags_as_string, result.bun_test_flags,
                    "Mismatch in bun_test_flags for args: {:?}",
                    $args
                );

                assert_eq!(
                    expected_pathspecs_as_string, result.pathspecs,
                    "Mismatch in pathspecs for args: {:?}",
                    $args
                );
            }};
        }

        // 1. Pathspecs only

        run_case!(
            &["file1.test.js", "src/"],
            (&[] as &[&str]),
            &["file1.test.js", "src/"]
        );

        // 2. Boolean flags and pathspecs

        run_case!(
            &["--todo", "file1.test.js", "--coverage"],
            &["--todo", "--coverage"],
            &["file1.test.js"]
        );

        // 3. Flags that require values

        run_case!(
            &["--seed", "12345", "test.ts", "--test-name-pattern", "foo"],
            &["--seed", "12345", "--test-name-pattern", "foo"],
            &["test.ts"]
        );

        // 4. NumericPreset flags which can optionally take a value

        run_case!(&["--bail", "3", "test.ts"], &["--bail", "3"], &["test.ts"]);

        run_case!(&["--bail", "test.ts"], &["--bail"], &["test.ts"]);

        run_case!(
            &["--max-concurrency", "not-a-number"],
            &["--max-concurrency"],
            &["not-a-number"]
        );

        // 5. Flags with values using '='

        run_case!(
            &["--seed=12345", "test.ts", "--test-name-pattern=foo"],
            &["--seed=12345", "--test-name-pattern=foo"],
            &["test.ts"]
        );

        // 6. A complex mix

        run_case!(
            &[
                "--coverage",
                "--timeout=10000",
                "path/to/test.js",
                "-u",
                "--bail",
                "5",
                "another/path/",
            ],
            &["--coverage", "--timeout=10000", "-u", "--bail", "5"],
            &["path/to/test.js", "another/path/"]
        );
    }

    #[test]
    fn parse_bun_test_help_on_bun_v1_2_23() {
        let bun_flags = parse_bun_test_help(BUN_TEST_HELP_ON_BUN_V1_2_23);

        macro_rules! check_all_expected_flags_exist {
            ($flag_type:ident, $source:ident) => {
                for flag in flag_names_only!($source().iter()) {
                    assert!(
                        bun_flags.$flag_type.contains(&flag),
                        "{:?} {:?}\n\
                        All known flags from source: {:?}\n\
                        Returned flags: {:?}",
                        stringify!($flag_type),
                        flag,
                        flag_names_only!($source().iter()),
                        bun_flags.$flag_type,
                    )
                }
            };
        }

        check_all_expected_flags_exist!(boolean, get_known_boolean_flags);
        check_all_expected_flags_exist!(numeric, get_known_numeric_flags);
        check_all_expected_flags_exist!(
            numeric_preset,
            get_known_numeric_with_default_flags
        );
        check_all_expected_flags_exist!(string, get_known_text_flags);
    }
}

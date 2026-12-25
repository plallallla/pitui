//! The user's settings of the desktop client, kept in `settings.json` under
//! the data directory: the automatic fetch interval, where clones go and how
//! a pull integrates the upstream.
//!
//! Nothing here asks the user anything. [`Settings::load`] reads the file and
//! answers the built-in settings for anything it cannot make sense of — a
//! missing file, one that is not JSON, a field of the wrong type, a file
//! written by a newer app — and it never writes, so a file this app cannot
//! read is left exactly as it was. [`Settings::save`] is the only thing that
//! writes, and it replaces the file whole through a temporary file renamed
//! over it: a crash or a pulled power cord leaves the old settings or the new
//! ones, never half of either.

use std::ffi::OsString;
use std::fs;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use pitui_git::desktop::sync_ops::PullStrategy;
use serde::{Deserialize, Serialize};

use crate::drafts::data_local_dir;

/// The `schema_version` this app writes, and the only one it reads: a file
/// with any other reads as the default settings.
pub const SCHEMA_VERSION: u32 = 1;

/// The settings file's name, under `pitui` in the user data directory.
const SETTINGS_FILE_NAME: &str = "settings.json";

/// What the automatic fetch offers, in the order the settings window lists
/// them: off, then the intervals to pick between. Every choice is a whole
/// number of minutes, and `None` alone means never.
pub const AUTO_FETCH_CHOICES: [Option<u32>; 6] =
    [None, Some(1), Some(5), Some(10), Some(30), Some(60)];

/// The user's settings: how often the app fetches by itself, where a clone
/// goes and how a pull integrates the upstream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// How many minutes to wait between two automatic fetches; `None` when the
    /// app never fetches by itself, which is also what a `0` means.
    pub auto_fetch_minutes: Option<u32>,
    /// The directory a clone is offered; `None` for the user's home directory,
    /// whatever [`clone_target`](Self::clone_target) finds that to be.
    pub clone_directory: Option<PathBuf>,
    /// How a pull integrates the upstream: the last choice of the pull dialog,
    /// what its next pull offers.
    pub pull_strategy: PullStrategy,
}

impl Default for Settings {
    /// A fetch every ten minutes, clones in the home directory and merges.
    fn default() -> Self {
        Self {
            auto_fetch_minutes: Some(10),
            clone_directory: None,
            pull_strategy: PullStrategy::default(),
        }
    }
}

impl Settings {
    /// The settings from `settings.json` under `pitui` in the user data
    /// directory, beside the drafts and the backups
    /// ([`data_local_dir`] says where that is). Whatever the file gets wrong
    /// costs the file, not the app: one that is missing, not JSON, of the
    /// wrong shape, written by a newer app, or holding a field of the wrong
    /// type reads as [`Settings::default`]. A field the file leaves out reads
    /// as its own default and one this app does not know is ignored. Nothing is
    /// written, so a broken file is neither renamed nor replaced here.
    pub fn load() -> Self {
        data_local_dir().map_or_else(Self::default, |base| read_at(&settings_in(&base)))
    }

    /// Saves the settings over that same file: the folder is created on the
    /// way, the settings are serialized before the disk is touched, and the
    /// file is replaced whole through `settings.json.tmp`. The error says what
    /// went wrong in one sentence, naming the file and never its path.
    pub fn save(&self) -> Result<(), String> {
        let Some(base) = data_local_dir() else {
            return Err("There is no user data directory to keep settings.json in.".to_owned());
        };
        self.write_to(&settings_in(&base))
    }

    /// How long to wait between two automatic fetches: sixty seconds a minute.
    /// `None` when they are off, which is what `0` minutes means however it got
    /// into the file.
    pub fn auto_fetch_interval(&self) -> Option<Duration> {
        self.auto_fetch_minutes
            .filter(|minutes| *minutes > 0)
            .map(|minutes| Duration::from_secs(u64::from(minutes) * 60))
    }

    /// Where a clone goes: the directory the user chose, else their home
    /// directory — `HOME` on unix, `USERPROFILE` and then `LOCALAPPDATA` on
    /// Windows, looked up the way [`data_local_dir`] looks its variables up —
    /// else the working directory. There is always an answer, so a clone dialog
    /// always has somewhere to offer.
    pub fn clone_target(&self) -> PathBuf {
        self.clone_target_from(|name| std::env::var_os(name))
    }

    /// [`clone_target`](Self::clone_target) over a variable lookup, so its
    /// fallbacks are testable without touching the process environment.
    fn clone_target_from(&self, lookup: impl Fn(&str) -> Option<OsString>) -> PathBuf {
        self.clone_directory.clone().unwrap_or_else(|| {
            home_dir_from(lookup)
                .or_else(|| std::env::current_dir().ok())
                .unwrap_or_else(|| PathBuf::from("."))
        })
    }

    /// [`save`](Self::save) to `path`, wherever that is, for the tests that
    /// keep a settings file in a temporary directory.
    #[cfg(test)]
    pub(crate) fn save_to(&self, path: &Path) -> Result<(), String> {
        self.write_to(path)
    }

    /// Writes the settings to `path` through a temporary file beside it.
    fn write_to(&self, path: &Path) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(&FileSettings::of(self))
            .map_err(|error| format!("settings.json could not be written: {error}."))?;
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent).map_err(|error| {
                format!("The folder for settings.json could not be created: {error}.")
            })?;
        }
        let tmp = beside(path, ".tmp");
        write_then_rename(&tmp, path, &bytes)
            .map_err(|error| format!("settings.json could not be saved: {error}."))
    }
}

/// [`Settings::load`] over any file path, for the tests that keep a settings
/// file in a temporary directory.
#[cfg(test)]
pub(crate) fn load_from(path: &Path) -> Settings {
    read_at(path)
}

/// The file as it is read and as it is written.
#[derive(Serialize, Deserialize)]
#[serde(default)]
struct FileSettings {
    schema_version: u32,
    auto_fetch_minutes: Option<u32>,
    clone_directory: Option<PathBuf>,
    /// `merge`, `rebase` or `ff-only`; anything else reads as `merge`.
    pull_strategy: String,
}

impl FileSettings {
    /// The file that holds `settings`.
    fn of(settings: &Settings) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            auto_fetch_minutes: settings.auto_fetch_minutes,
            clone_directory: settings.clone_directory.clone(),
            pull_strategy: strategy_name(settings.pull_strategy).to_string(),
        }
    }
}

impl Default for FileSettings {
    /// What a file that leaves everything out says: the built-in settings, so
    /// a hand-trimmed file keeps the interval the app ships with.
    fn default() -> Self {
        Self::of(&Settings::default())
    }
}

/// Reads the file at `path`, answering [`Settings::default`] for anything this
/// app cannot make sense of. The version decides first: a file from a newer app
/// may look like anything, and nothing in it is this app's to interpret.
fn read_at(path: &Path) -> Settings {
    let Ok(bytes) = fs::read(path) else {
        return Settings::default();
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Settings::default();
    };
    let version = value
        .get("schema_version")
        .and_then(serde_json::Value::as_u64);
    if version != Some(u64::from(SCHEMA_VERSION)) {
        return Settings::default();
    }
    serde_json::from_value::<FileSettings>(value)
        .map(|file| Settings {
            auto_fetch_minutes: file.auto_fetch_minutes,
            clone_directory: file.clone_directory,
            pull_strategy: strategy_named(&file.pull_strategy),
        })
        .unwrap_or_default()
}

/// `strategy` as the file names it.
fn strategy_name(strategy: PullStrategy) -> &'static str {
    match strategy {
        PullStrategy::Merge => "merge",
        PullStrategy::Rebase => "rebase",
        PullStrategy::FastForwardOnly => "ff-only",
    }
}

/// The strategy the file names; a name this app does not know reads as the
/// merge, so a file from elsewhere never keeps a pull from running.
fn strategy_named(name: &str) -> PullStrategy {
    match name {
        "rebase" => PullStrategy::Rebase,
        "ff-only" => PullStrategy::FastForwardOnly,
        _ => PullStrategy::Merge,
    }
}

/// The settings file under the user data directory `base`.
fn settings_in(base: &Path) -> PathBuf {
    base.join("pitui").join(SETTINGS_FILE_NAME)
}

/// `path` with `suffix` appended to its file name: where the temporary file of
/// a save goes, next to the file it replaces.
fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path
        .file_name()
        .map(std::ffi::OsStr::to_os_string)
        .unwrap_or_default();
    name.push(suffix);
    path.with_file_name(name)
}

/// The user's home directory on this machine: `HOME` on unix, `USERPROFILE`
/// and then `LOCALAPPDATA` on Windows. `None` when they are all unset or empty.
fn home_dir_from(lookup: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    #[cfg(not(windows))]
    let dir = lookup("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from);
    #[cfg(windows)]
    let dir = lookup("USERPROFILE")
        .or_else(|| lookup("LOCALAPPDATA"))
        .filter(|home| !home.is_empty())
        .map(PathBuf::from);
    dir
}

/// Writes `bytes` to `tmp`, flushed to the file, then renames it over
/// `target`. Whatever fails takes the temporary file along. The same dance as
/// `drafts.rs` and `config.rs`, kept here too: a setting, a draft and the
/// repository book are different files, and none of these modules should own
/// the others' directory.
fn write_then_rename(tmp: &Path, target: &Path, bytes: &[u8]) -> io::Result<()> {
    let written = (|| -> io::Result<()> {
        let mut writer = BufWriter::new(fs::File::create(tmp)?);
        writer.write_all(bytes)?;
        writer.flush()
    })();
    let renamed = written.and_then(|()| fs::rename(tmp, target));
    if let Err(error) = renamed {
        let _ = fs::remove_file(tmp);
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A settings file holding `text`, in a directory of its own.
    fn file_with(text: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, text).unwrap();
        (dir, path)
    }

    /// The file names in `dir`, sorted, so a listing can be asserted on.
    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        names
    }

    /// A lookup that answers `None` to everything: a machine with no home.
    fn nothing(_: &str) -> Option<OsString> {
        None
    }

    #[test]
    fn the_built_in_settings_fetch_every_ten_minutes_into_the_home_directory() {
        assert_eq!(
            Settings::default(),
            Settings {
                auto_fetch_minutes: Some(10),
                clone_directory: None,
                pull_strategy: PullStrategy::Merge,
            }
        );
    }

    #[test]
    fn a_settings_file_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let settings = Settings {
            auto_fetch_minutes: Some(30),
            clone_directory: Some(PathBuf::from("/Users/me/src")),
            pull_strategy: PullStrategy::Merge,
        };
        settings.save_to(&path).unwrap();
        assert_eq!(load_from(&path), settings);
        // And off, with no directory chosen.
        let off = Settings {
            auto_fetch_minutes: None,
            clone_directory: None,
            pull_strategy: PullStrategy::Merge,
        };
        off.save_to(&path).unwrap();
        assert_eq!(load_from(&path), off);
    }

    #[test]
    fn a_missing_file_is_the_built_in_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nowhere").join("settings.json");
        assert_eq!(load_from(&path), Settings::default());
    }

    #[test]
    fn a_corrupt_file_reads_as_the_default_and_is_left_alone() {
        let (dir, path) = file_with("{ this is not a settings file");
        let original = std::fs::read(&path).unwrap();
        assert_eq!(load_from(&path), Settings::default());
        // Nothing was renamed, copied or written.
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert_eq!(names_in(dir.path()), ["settings.json"]);
    }

    #[test]
    fn a_file_that_is_not_an_object_reads_as_the_default() {
        for text in ["[1, 2, 3]", "\"settings\"", "7", "", "  "] {
            let (_dir, path) = file_with(text);
            assert_eq!(load_from(&path), Settings::default(), "{text:?}");
        }
    }

    #[test]
    fn a_file_with_no_version_reads_as_the_default() {
        for text in [
            "{}",
            "{\"auto_fetch_minutes\": 10}",
            "{\"schema_version\": \"1\", \"auto_fetch_minutes\": 10}",
            "{\"schema_version\": 1.5, \"auto_fetch_minutes\": 10}",
        ] {
            let (_dir, path) = file_with(text);
            assert_eq!(load_from(&path), Settings::default(), "{text:?}");
        }
    }

    #[test]
    fn a_file_from_a_newer_app_reads_as_the_default() {
        let original = "{\"schema_version\": 2, \"auto_fetch_minutes\": 30, \"future\": true}";
        let (dir, path) = file_with(original);
        assert_eq!(load_from(&path), Settings::default());
        assert_eq!(names_in(dir.path()), ["settings.json"]);
        // Version zero is not a version this app ever wrote.
        let (_dir, path) = file_with("{\"schema_version\": 0, \"auto_fetch_minutes\": 30}");
        assert_eq!(load_from(&path), Settings::default());
    }

    #[test]
    fn a_field_of_the_wrong_type_costs_the_whole_file() {
        for text in [
            "{\"schema_version\": 1, \"auto_fetch_minutes\": \"10\"}",
            "{\"schema_version\": 1, \"auto_fetch_minutes\": -1}",
            "{\"schema_version\": 1, \"auto_fetch_minutes\": 1.5}",
            "{\"schema_version\": 1, \"clone_directory\": 7}",
            "{\"schema_version\": 1, \"clone_directory\": [\"/a\", \"/b\"]}",
        ] {
            let (_dir, path) = file_with(text);
            assert_eq!(load_from(&path), Settings::default(), "{text:?}");
        }
    }

    #[test]
    fn null_fields_mean_off_and_the_home_directory() {
        let (_dir, path) = file_with(
            "{\"schema_version\": 1, \"auto_fetch_minutes\": null, \"clone_directory\": null}",
        );
        assert_eq!(
            load_from(&path),
            Settings {
                auto_fetch_minutes: None,
                clone_directory: None,
                pull_strategy: PullStrategy::Merge,
            }
        );
    }

    #[test]
    fn a_field_the_file_leaves_out_reads_as_its_own_default() {
        let (_dir, path) = file_with("{\"schema_version\": 1}");
        assert_eq!(load_from(&path), Settings::default());
        let (_dir, path) =
            file_with("{\"schema_version\": 1, \"clone_directory\": \"/Users/me/src\"}");
        assert_eq!(
            load_from(&path),
            Settings {
                auto_fetch_minutes: Some(10),
                clone_directory: Some(PathBuf::from("/Users/me/src")),
                pull_strategy: PullStrategy::Merge,
            }
        );
        let (_dir, path) = file_with("{\"schema_version\": 1, \"auto_fetch_minutes\": 1}");
        assert_eq!(
            load_from(&path),
            Settings {
                auto_fetch_minutes: Some(1),
                clone_directory: None,
                pull_strategy: PullStrategy::Merge,
            }
        );
    }

    #[test]
    fn a_field_this_app_does_not_know_is_ignored() {
        let (_dir, path) = file_with(
            "{\"schema_version\": 1, \"auto_fetch_minutes\": 5, \"clone_directory\": \"/srv\", \
             \"accounts\": [{\"host\": \"github.com\"}], \"theme\": \"dark\"}",
        );
        assert_eq!(
            load_from(&path),
            Settings {
                auto_fetch_minutes: Some(5),
                clone_directory: Some(PathBuf::from("/srv")),
                pull_strategy: PullStrategy::Merge,
            }
        );
    }

    #[test]
    fn the_interval_is_sixty_seconds_a_minute_and_zero_is_off() {
        let with = |minutes: Option<u32>| Settings {
            auto_fetch_minutes: minutes,
            clone_directory: None,
            pull_strategy: PullStrategy::Merge,
        };
        assert_eq!(
            with(Some(1)).auto_fetch_interval(),
            Some(Duration::from_secs(60))
        );
        assert_eq!(
            with(Some(10)).auto_fetch_interval(),
            Some(Duration::from_secs(600))
        );
        assert_eq!(
            with(Some(60)).auto_fetch_interval(),
            Some(Duration::from_secs(3_600))
        );
        assert_eq!(with(Some(0)).auto_fetch_interval(), None);
        assert_eq!(with(None).auto_fetch_interval(), None);
    }

    #[test]
    fn every_choice_is_off_or_a_whole_number_of_minutes() {
        assert_eq!(
            AUTO_FETCH_CHOICES,
            [None, Some(1), Some(5), Some(10), Some(30), Some(60)]
        );
        let intervals: Vec<Option<Duration>> = AUTO_FETCH_CHOICES
            .iter()
            .map(|minutes| {
                Settings {
                    auto_fetch_minutes: *minutes,
                    clone_directory: None,
                    pull_strategy: PullStrategy::Merge,
                }
                .auto_fetch_interval()
            })
            .collect();
        assert_eq!(
            intervals,
            [
                None,
                Some(Duration::from_secs(60)),
                Some(Duration::from_secs(300)),
                Some(Duration::from_secs(600)),
                Some(Duration::from_secs(1_800)),
                Some(Duration::from_secs(3_600)),
            ]
        );
        // The default is one of the choices, so the window can show it as taken.
        assert!(AUTO_FETCH_CHOICES.contains(&Settings::default().auto_fetch_minutes));
    }

    #[test]
    fn the_clone_target_is_the_chosen_directory_or_the_home_directory() {
        // The home directory under the name each platform keeps it.
        let home =
            |name: &str| (name == "HOME" || name == "USERPROFILE").then(|| "/Users/me".into());
        let chosen = Settings {
            auto_fetch_minutes: None,
            clone_directory: Some(PathBuf::from("/Volumes/Work/src")),
            pull_strategy: PullStrategy::Merge,
        };
        // A chosen directory wins, whatever the machine says.
        assert_eq!(
            chosen.clone_target_from(home),
            PathBuf::from("/Volumes/Work/src")
        );
        assert_eq!(
            chosen.clone_target_from(nothing),
            PathBuf::from("/Volumes/Work/src")
        );
        let default = Settings::default();
        assert_eq!(default.clone_target_from(home), PathBuf::from("/Users/me"));
    }

    #[test]
    fn without_a_home_directory_the_clone_target_is_the_working_directory() {
        let default = Settings::default();
        assert_eq!(
            default.clone_target_from(nothing),
            std::env::current_dir().unwrap()
        );
        // An empty variable counts as unset, the way an empty XDG one does.
        let empty =
            |name: &str| (name == "HOME" || name == "USERPROFILE").then(|| String::new().into());
        assert_eq!(
            default.clone_target_from(empty),
            std::env::current_dir().unwrap()
        );
    }

    #[test]
    #[cfg(windows)]
    fn the_home_directory_on_windows_is_the_user_profile_then_local_app_data() {
        let both = |name: &str| match name {
            "USERPROFILE" => Some("C:\\Users\\me".into()),
            "LOCALAPPDATA" => Some("C:\\Users\\me\\AppData\\Local".into()),
            _ => None,
        };
        assert_eq!(home_dir_from(both), Some(PathBuf::from("C:\\Users\\me")));
        let appdata =
            |name: &str| (name == "LOCALAPPDATA").then(|| "C:\\Users\\me\\AppData\\Local".into());
        assert_eq!(
            home_dir_from(appdata),
            Some(PathBuf::from("C:\\Users\\me\\AppData\\Local"))
        );
        assert_eq!(home_dir_from(|_| None), None);
    }

    #[test]
    fn saving_creates_the_folder_and_leaves_only_the_settings_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pitui").join("settings.json");
        let settings = Settings {
            auto_fetch_minutes: Some(5),
            clone_directory: None,
            pull_strategy: PullStrategy::Merge,
        };
        settings.save_to(&path).unwrap();
        assert_eq!(names_in(&dir.path().join("pitui")), ["settings.json"]);
        assert_eq!(load_from(&path), settings);
        // Saving over it replaces it, and still leaves nothing else behind.
        settings.save_to(&path).unwrap();
        assert_eq!(names_in(&dir.path().join("pitui")), ["settings.json"]);
    }

    #[test]
    fn the_file_has_the_documented_shape() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let settings = Settings {
            auto_fetch_minutes: Some(10),
            clone_directory: None,
            pull_strategy: PullStrategy::Merge,
        };
        settings.save_to(&path).unwrap();
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "schema_version": 1,
                "auto_fetch_minutes": 10,
                "clone_directory": null,
                "pull_strategy": "merge",
            })
        );
    }

    #[test]
    fn a_pull_strategy_the_file_names_is_kept_and_another_name_is_the_merge() {
        for (text, strategy) in [
            ("rebase", PullStrategy::Rebase),
            ("ff-only", PullStrategy::FastForwardOnly),
            ("merge", PullStrategy::Merge),
            ("squash", PullStrategy::Merge),
        ] {
            let (_dir, path) = file_with(&format!(
                "{{\"schema_version\": 1, \"pull_strategy\": \"{text}\"}}"
            ));
            assert_eq!(load_from(&path).pull_strategy, strategy, "{text}");
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let settings = Settings {
            pull_strategy: PullStrategy::Rebase,
            ..Settings::default()
        };
        settings.save_to(&path).unwrap();
        assert_eq!(load_from(&path), settings);
    }

    #[test]
    fn the_settings_file_lives_under_pitui_in_the_data_directory() {
        assert_eq!(
            settings_in(Path::new("/Users/me/Library/Application Support")),
            PathBuf::from("/Users/me/Library/Application Support/pitui/settings.json")
        );
    }

    #[test]
    fn a_save_that_cannot_finish_says_what_went_wrong_and_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        // The target is a directory, so the rename cannot succeed.
        let target = dir.path().join("settings.json");
        std::fs::create_dir(&target).unwrap();
        let error = Settings::default().save_to(&target).unwrap_err();
        assert!(error.contains("settings.json"), "{error}");
        assert!(
            !error.contains(dir.path().to_string_lossy().as_ref()),
            "{error}"
        );
        assert!(error.ends_with('.'), "{error}");
        assert_eq!(names_in(dir.path()), ["settings.json"]);
        assert!(target.is_dir());
    }
}

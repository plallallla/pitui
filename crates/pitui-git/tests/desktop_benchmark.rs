//! Integration tests for the benchmark of the desktop client, all against
//! throwaway repositories on disk: a fixture built with the shape it promises and
//! with the same bytes in a second directory; a benchmark that records a sample
//! per query and leaves every ref where it was, and whose report names the
//! environment and the timings and nothing of the repository; a repository of one
//! commit, which has no `HEAD~1` to compare against; and the whole benchmark on
//! the default fixture, which is ignored because it takes minutes.

use std::{fs, path::PathBuf, process::Command};

use pitui_git::desktop::benchmark::{
    Built, Fixture, MAX_ITERATIONS, build, json, markdown, measure, run,
};
use tempfile::TempDir;

const AUTHOR: &str = "Pitui Benchmark";

/// Variables that would point the throwaway repository at the caller's, for
/// example when the tests run from inside a Git hook.
const INHERITED_REPO_ENV: [&str; 6] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
];

/// Identity the caller's environment may already carry; the throwaway
/// repositories name their own.
const INHERITED_IDENTITY_ENV: [&str; 4] = [
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
];

/// The queries the benchmark times, in the order the report lists them.
const SAMPLE_NAMES: [&str; 8] = [
    "refs",
    "history first page",
    "details of HEAD",
    "compare HEAD~1..HEAD",
    "patch of one file",
    "status",
    "search by subject",
    "reflog",
];

/// A fixture repository in `<temp>/repo`, built by the client itself into a
/// directory that did not exist. The Git of the fixture reads it back with an
/// empty configuration of its own; the boundary under test runs with this
/// process's, which is the point — the repository has to configure what a host
/// could otherwise decide.
struct Repo {
    _temp: TempDir,
    config: PathBuf,
    path: PathBuf,
    built: Built,
}

impl Repo {
    fn new(fixture: &Fixture) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("gitconfig");
        fs::write(&config, "").unwrap();
        let path = temp.path().join("repo");
        let built = build(&path, fixture).unwrap();
        Self {
            _temp: temp,
            config,
            path,
            built,
        }
    }

    /// The Git process of the fixture: an empty configuration of its own, and
    /// neither a repository nor an identity of the caller's environment.
    fn command(&self) -> Command {
        let mut command = Command::new("git");
        command
            .current_dir(&self.path)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &self.config)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_EDITOR", ":");
        for name in INHERITED_REPO_ENV {
            command.env_remove(name);
        }
        for name in INHERITED_IDENTITY_ENV {
            command.env_remove(name);
        }
        command
    }

    fn git(&self, args: &[&str]) -> String {
        let output = self
            .command()
            .args(args)
            .output()
            .expect("git executable to run");
        assert!(
            output.status.success(),
            "git {} failed: {}",
            args.join(" "),
            flat(&String::from_utf8_lossy(&output.stderr))
        );
        String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_string()
    }
}

/// `text` on one line: a diagnostic that wraps is a diagnostic nobody reads.
fn flat(text: &str) -> String {
    text.trim_end().replace('\n', " | ")
}

/// Whether `text` is made of balanced braces, brackets and closed strings: the
/// first question a JSON reader asks, asked without a JSON reader.
fn balanced(text: &str) -> bool {
    let mut depth = 0i64;
    let mut in_string = false;
    let mut escaped = false;
    for character in text.chars() {
        if in_string {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
            continue;
        }
        match character {
            '"' => in_string = true,
            '{' | '[' => depth += 1,
            '}' | ']' => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0 && !in_string && !escaped
}

#[test]
fn a_small_fixture_is_built_with_the_promised_shape() {
    let fixture = Fixture {
        commits: 12,
        files: 6,
        edits_per_commit: 3,
        bytes_per_file: 128,
    };
    let repo = Repo::new(&fixture);
    assert_eq!(repo.built.commits, 12);
    assert_eq!(repo.built.files, 6);
    // Every file reached the size it was written for.
    assert!(repo.built.bytes >= 6 * 128, "{}", repo.built.bytes);
    assert_eq!(repo.git(&["rev-list", "--count", "HEAD"]), "12");
    assert_eq!(repo.git(&["ls-files"]).lines().count(), 6);
    // The tree is clean: every edit went into a commit.
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
    assert_eq!(repo.git(&["branch", "--show-current"]), "main");
    // The identity is the fixture's, not the machine's.
    assert_eq!(repo.git(&["config", "user.name"]), AUTHOR);
    // Nothing works in the background while the fixture is built or timed: the
    // maintenance `git commit` starts once enough loose objects pile up packs
    // them and removes the directories they lay in, so a commit made at that
    // moment cannot write its own object — and it would take the machine's time
    // away from the timings.
    assert_eq!(repo.git(&["config", "--get", "maintenance.auto"]), "false");
    assert_eq!(repo.git(&["config", "--get", "gc.auto"]), "0");
    let packs = fs::read_dir(repo.path.join(".git").join("objects").join("pack"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.to_string_lossy().ends_with(".pack"))
        .count();
    assert_eq!(
        packs, 0,
        "a pack means maintenance ran while the fixture was built"
    );
    // Fixed content, fixed messages, fixed dates and a fixed identity: a second
    // build in another directory ends at the very same commit.
    let again = Repo::new(&fixture);
    assert_eq!(
        repo.git(&["rev-parse", "HEAD"]),
        again.git(&["rev-parse", "HEAD"])
    );
    assert_eq!(repo.built.bytes, again.built.bytes);
    assert_eq!(
        repo.git(&["log", "--format=%s"]),
        again.git(&["log", "--format=%s"])
    );
}

#[test]
fn the_benchmark_records_samples_and_leaves_every_ref_where_it_was() {
    let fixture = Fixture {
        commits: 30,
        files: 10,
        edits_per_commit: 3,
        bytes_per_file: 256,
    };
    let repo = Repo::new(&fixture);
    let refs = repo.git(&["for-each-ref"]);
    let head = repo.git(&["rev-parse", "HEAD"]);
    let report = run(&repo.path, &fixture, 2).unwrap();

    // Reading moved nothing: same refs, same HEAD, same clean tree.
    assert_eq!(repo.git(&["for-each-ref"]), refs);
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
    assert_eq!(repo.git(&["status", "--porcelain"]), "");

    // One sample per query, in the order they were timed.
    let names = report
        .samples
        .iter()
        .map(|sample| sample.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(names, SAMPLE_NAMES);
    assert_eq!(report.environment.commits, 30);
    assert_eq!(report.environment.files, 10);
    assert_eq!(report.environment.pitui_git, env!("CARGO_PKG_VERSION"));
    assert_eq!(
        report.environment.git,
        repo.git(&["--version"]),
        "{}",
        report.environment.git
    );
    assert_eq!(report.environment.os, std::env::consts::OS);
    assert_eq!(report.environment.arch, std::env::consts::ARCH);
    assert!(report.environment.cpus >= 1);

    let mut total = std::time::Duration::ZERO;
    for sample in &report.samples {
        assert_eq!(sample.iterations, 2, "{}", sample.name);
        assert!(
            sample.fastest <= sample.median,
            "{}: {:?}",
            sample.name,
            sample
        );
        assert!(
            sample.median <= sample.slowest,
            "{}: {:?}",
            sample.name,
            sample
        );
        assert!(sample.total >= sample.slowest, "{}", sample.name);
        total += sample.total;
    }
    assert_eq!(report.total, total);

    // The Markdown names every query and the Git that answered.
    let markdown = markdown(&report);
    assert!(
        markdown.contains("# Pitui Git benchmark"),
        "{}",
        flat(&markdown)
    );
    assert!(
        markdown.contains(&report.environment.git),
        "{}",
        flat(&markdown)
    );
    for sample in &report.samples {
        assert!(markdown.contains(&sample.name), "{}", flat(&markdown));
        assert!(
            markdown.contains(&format!("| {} | 2 |", sample.name)),
            "{}",
            flat(&markdown)
        );
    }

    // The JSON is one object with its samples in it, and it closes.
    let json = json(&report);
    assert!(json.starts_with("{\"environment\":{"), "{}", flat(&json));
    assert!(json.contains("\"samples\":["), "{}", flat(&json));
    assert!(json.contains("\"total_ms\":"), "{}", flat(&json));
    for sample in &report.samples {
        assert!(
            json.contains(&format!("\"name\":\"{}\"", sample.name)),
            "{}",
            flat(&json)
        );
    }
    assert!(json.ends_with('}'), "{}", flat(&json));
    assert!(balanced(&json), "{}", flat(&json));

    // Nothing of the repository is in either: no path, no file name, no word of
    // a file, no subject of a commit.
    let text = format!("{}{}", markdown, json);
    assert!(
        !text.contains(&repo.path.to_string_lossy().to_string()),
        "{}",
        flat(&text)
    );
    assert!(!text.contains("file-0000"), "{}", flat(&text));
    assert!(!text.contains("alpha"), "{}", flat(&text));
    assert!(!text.contains("edit "), "{}", flat(&text));
    assert!(!markdown.contains('/'), "{}", flat(&markdown));
}

#[test]
fn a_repository_of_one_commit_is_read_against_the_empty_tree() {
    // There is no `HEAD~1` here, so the comparison and the patch are made against
    // the empty tree, which is what the client does for a root commit.
    let fixture = Fixture {
        commits: 1,
        files: 4,
        edits_per_commit: 2,
        bytes_per_file: 64,
    };
    let repo = Repo::new(&fixture);
    let report = run(&repo.path, &fixture, 2).unwrap();
    assert_eq!(report.samples.len(), SAMPLE_NAMES.len());
    for sample in &report.samples {
        assert_eq!(sample.iterations, 2, "{}", sample.name);
    }
    // The patch is the whole file, and its bytes are what Git printed for it.
    let patch = report
        .samples
        .iter()
        .find(|sample| sample.name == "patch of one file")
        .expect("the patch is one of the samples");
    assert!(patch.bytes >= 64, "{}", patch.bytes);
    // Every other query answers with rows the boundary parsed, so no bytes.
    assert!(
        report
            .samples
            .iter()
            .filter(|sample| sample.name != "patch of one file")
            .all(|sample| sample.bytes == 0)
    );
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}

#[test]
fn the_iteration_count_is_clamped_and_a_run_below_one_still_runs() {
    let fixture = Fixture {
        commits: 1,
        files: 2,
        edits_per_commit: 1,
        bytes_per_file: 32,
    };
    let repo = Repo::new(&fixture);
    for sample in run(&repo.path, &fixture, 0).unwrap().samples {
        // Never none at all.
        assert_eq!(sample.iterations, 1, "{}", sample.name);
    }
    // A query that needs no Git shows the clamp on its own: a hundred recorded
    // runs, and the bytes of the last one.
    let sample = measure("nothing", usize::MAX, || Ok(4)).unwrap();
    assert_eq!(sample.iterations, MAX_ITERATIONS);
    assert_eq!(sample.bytes, 4);
    assert!(sample.fastest <= sample.median);
    assert!(sample.median <= sample.slowest);
    assert!(sample.total >= sample.slowest);
}

/// The whole benchmark on the fixture the numbers of this client are quoted for:
/// 2000 commits over 300 files, ten iterations of every query. Building it takes
/// minutes of Git processes, so it never runs on its own — not in CI and not in a
/// plain `cargo test`. This is how it runs:
///
/// ```text
/// cargo test --manifest-path crates/pitui-git/Cargo.toml --release --test desktop_benchmark -- --ignored --nocapture
/// ```
#[ignore]
#[test]
fn the_full_fixture_benchmark_prints_its_report() {
    let fixture = Fixture::default();
    let repo = Repo::new(&fixture);
    assert_eq!(repo.built.commits, fixture.commits);
    assert_eq!(repo.built.files, fixture.files);
    assert_eq!(
        repo.git(&["rev-list", "--count", "HEAD"]),
        fixture.commits.to_string()
    );
    let report = run(&repo.path, &fixture, 10).unwrap();
    assert_eq!(report.samples.len(), SAMPLE_NAMES.len());
    for sample in &report.samples {
        assert_eq!(sample.iterations, 10, "{}", sample.name);
        assert!(sample.fastest <= sample.median, "{}", sample.name);
        assert!(sample.median <= sample.slowest, "{}", sample.name);
    }
    print!("{}", markdown(&report));
    println!("{}", json(&report));
}

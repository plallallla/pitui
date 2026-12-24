//! Integration tests for the commit search: the text a search box typed, looked
//! for in the message, the author, the object id, the changed paths and the patch
//! of the commits of a throwaway repository — and the refusals that come before
//! Git runs.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use pitui_git::desktop::search::{
    MAX_HITS, SearchError, SearchHit, SearchOutcome, SearchQuery, search,
};
use tempfile::TempDir;

const AUTHOR: &str = "Pitui Test";
const EMAIL: &str = "pitui@example.invalid";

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

/// A throwaway directory, with an empty Git configuration of its own so nothing
/// from the host (signing, hooks, line endings, ignore files, identity) reaches
/// the tests, and the empty ignore file every repository it makes is pointed at.
struct Fixture {
    temp: TempDir,
    config: PathBuf,
    ignores: PathBuf,
}

impl Fixture {
    fn empty() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("gitconfig");
        fs::write(&config, "").unwrap();
        let ignores = temp.path().join("gitignore");
        fs::write(&ignores, "").unwrap();
        Self {
            temp,
            config,
            ignores,
        }
    }

    /// A repository in `<temp>/repo`, on `main`, without any commit.
    fn repo() -> Self {
        let fixture = Self::empty();
        let path = fixture.path().join("repo");
        fs::create_dir(&path).unwrap();
        fixture.git_in(&path, &["init", "--quiet", "-b", "main"]);
        fixture.configure(&path);
        fixture
    }

    /// The files a test writes are the same bytes everywhere, and nothing the
    /// host ignores is hidden from the search.
    fn configure(&self, path: &Path) {
        self.git_in(path, &["config", "core.autocrlf", "false"]);
        self.git_in(path, &["config", "user.name", AUTHOR]);
        self.git_in(path, &["config", "user.email", EMAIL]);
        let ignores = self.ignores.to_string_lossy().to_string();
        self.git_in(path, &["config", "core.excludesFile", ignores.as_str()]);
    }

    /// The directory everything of this fixture lives in.
    fn path(&self) -> &Path {
        self.temp.path()
    }

    /// The Git process of the fixture: an empty configuration of its own, and no
    /// repository or identity of the caller's environment.
    fn command(&self, directory: &Path) -> Command {
        let mut command = Command::new("git");
        command
            .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
            .current_dir(directory)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &self.config)
            .env("GIT_TERMINAL_PROMPT", "0");
        for name in INHERITED_REPO_ENV {
            command.env_remove(name);
        }
        for name in INHERITED_IDENTITY_ENV {
            command.env_remove(name);
        }
        command
    }

    fn git_in(&self, directory: &Path, args: &[&str]) -> String {
        let output = self.command(directory).args(args).output().unwrap();
        assert!(
            output.status.success(),
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }
}

/// A repository in `<temp>/repo` with a configuration of its own: what the
/// search reads.
struct Worktree {
    fixture: Fixture,
    repo: PathBuf,
}

impl Worktree {
    fn new() -> Self {
        let fixture = Fixture::repo();
        let repo = fixture.path().join("repo");
        Self { fixture, repo }
    }

    fn git(&self, args: &[&str]) -> String {
        self.fixture.git_in(&self.repo, args)
    }

    /// Writes a file with the bytes it is given, stages it and commits it as the
    /// identity of the repository.
    fn commit_file(&self, name: &str, contents: &str, message: &str) -> String {
        self.commit_file_as(AUTHOR, EMAIL, name, contents, message)
    }

    /// Same as [`Worktree::commit_file`], committed by another author.
    fn commit_file_as(
        &self,
        author: &str,
        email: &str,
        name: &str,
        contents: &str,
        message: &str,
    ) -> String {
        let path = self.repo.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, contents).unwrap();
        self.git(&["add", "--all"]);
        let output = self
            .fixture
            .command(&self.repo)
            .args(["commit", "--quiet", "-m", message])
            .env("GIT_AUTHOR_NAME", author)
            .env("GIT_AUTHOR_EMAIL", email)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git commit failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        self.head()
    }

    /// The full object id of `HEAD`.
    fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }

    /// Runs the search, reporting what Git said when it did not answer.
    fn outcome(&self, query: &SearchQuery) -> SearchOutcome {
        match search(&self.repo, query) {
            Ok(outcome) => outcome,
            Err(error) => panic!("search failed: {error}"),
        }
    }

    /// The subjects of the hits of a search, in the order they came back.
    fn subjects(&self, query: &SearchQuery) -> Vec<String> {
        self.outcome(query)
            .hits
            .into_iter()
            .map(|hit| hit.subject)
            .collect()
    }
}

/// The subjects of `hits`, for a message that says what a search found.
fn subjects_of(hits: &[SearchHit]) -> Vec<&str> {
    hits.iter().map(|hit| hit.subject.as_str()).collect()
}

/// A query with every field empty and room for fifty hits.
fn query() -> SearchQuery {
    SearchQuery {
        limit: 50,
        ..SearchQuery::default()
    }
}

#[test]
fn a_message_matches_the_subject_and_the_body_ignoring_case() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "a\n", "Add the parser");
    worktree.commit_file(
        "b.txt",
        "b\n",
        "Close a regression\n\nthe PARSER is faster now\n",
    );
    worktree.commit_file("c.txt", "c\n", "Add something else");

    // In a subject, and in capitals.
    assert_eq!(
        worktree.subjects(&SearchQuery {
            message: "REGRESSION".into(),
            ..query()
        }),
        ["Close a regression"]
    );
    // In the body below the subject, where no subject says it.
    assert_eq!(
        worktree.subjects(&SearchQuery {
            message: "faster now".into(),
            ..query()
        }),
        ["Close a regression"]
    );
    // Both, newest first.
    assert_eq!(
        worktree.subjects(&SearchQuery {
            message: "parser".into(),
            ..query()
        }),
        ["Close a regression", "Add the parser"]
    );
    assert!(
        worktree
            .subjects(&SearchQuery {
                message: "tokenizer".into(),
                ..query()
            })
            .is_empty()
    );
}

#[test]
fn an_author_matches_by_name_and_by_email_ignoring_case() {
    let worktree = Worktree::new();
    let ada = worktree.commit_file_as(
        "Ada Lovelace",
        "ada@example.invalid",
        "a.txt",
        "a\n",
        "First change",
    );
    worktree.commit_file_as(
        "Grace Hopper",
        "grace@example.invalid",
        "b.txt",
        "b\n",
        "Second change",
    );

    // By family name, and by the whole name.
    for author in ["lovelace", "ADA LOVELACE"] {
        let hits = worktree
            .outcome(&SearchQuery {
                author: author.into(),
                ..query()
            })
            .hits;
        assert_eq!(hits.len(), 1, "{author}: {:?}", subjects_of(&hits));
        assert_eq!(hits[0].oid, ada, "{author}");
        assert_eq!(hits[0].author, "Ada Lovelace", "{author}");
    }
    // By the email, in capitals and without the domain.
    for author in ["ADA@EXAMPLE.INVALID", "grace@"] {
        let hits = worktree
            .outcome(&SearchQuery {
                author: author.into(),
                ..query()
            })
            .hits;
        assert_eq!(hits.len(), 1, "{author}: {:?}", subjects_of(&hits));
    }
    assert_eq!(
        worktree
            .outcome(&SearchQuery {
                author: "grace@example".into(),
                ..query()
            })
            .hits[0]
            .author_email,
        "grace@example.invalid"
    );
    // The text has to appear as it was typed: two swapped words name nobody.
    assert!(
        worktree
            .subjects(&SearchQuery {
                author: "Hopper Grace".into(),
                ..query()
            })
            .is_empty()
    );
}

#[test]
fn the_fields_of_one_query_are_requirements() {
    let worktree = Worktree::new();
    worktree.commit_file_as(
        "Ada Lovelace",
        "ada@example.invalid",
        "a.txt",
        "a\n",
        "Add alpha",
    );
    worktree.commit_file_as(
        "Grace Hopper",
        "grace@example.invalid",
        "b.txt",
        "b\n",
        "Add beta",
    );
    worktree.commit_file_as(
        "Ada Lovelace",
        "ada@example.invalid",
        "c.txt",
        "c\n",
        "Close gamma",
    );

    // Each field alone finds two commits; together they find the one both name.
    assert_eq!(
        worktree.subjects(&SearchQuery {
            message: "Add".into(),
            ..query()
        }),
        ["Add beta", "Add alpha"]
    );
    assert_eq!(
        worktree.subjects(&SearchQuery {
            author: "Ada".into(),
            ..query()
        }),
        ["Close gamma", "Add alpha"]
    );
    assert_eq!(
        worktree.subjects(&SearchQuery {
            message: "Add".into(),
            author: "Ada Lovelace".into(),
            ..query()
        }),
        ["Add alpha"]
    );
    assert!(
        worktree
            .subjects(&SearchQuery {
                message: "Close".into(),
                author: "Grace".into(),
                ..query()
            })
            .is_empty()
    );
}

#[test]
fn a_hit_carries_the_commit_the_way_the_history_does() {
    let worktree = Worktree::new();
    let root = worktree.commit_file("a.txt", "a\n", "Root of the history");
    worktree.git(&["checkout", "--quiet", "-b", "topic"]);
    let topic = worktree.commit_file("b.txt", "b\n", "Branch work");
    worktree.git(&["checkout", "--quiet", "main"]);
    worktree.git(&[
        "merge",
        "--quiet",
        "--no-ff",
        "-m",
        "Merge the branch",
        "topic",
    ]);
    worktree.git(&["tag", "v1"]);

    // The record: the id, the two parents of a merge, the people, the date, the
    // subject and every ref that points at the commit.
    let hits = worktree
        .outcome(&SearchQuery {
            message: "Merge the branch".into(),
            ..query()
        })
        .hits;
    assert_eq!(hits.len(), 1);
    let hit = &hits[0];
    assert_eq!(hit.oid, worktree.head());
    assert_eq!(hit.parents, vec![root.clone(), topic.clone()]);
    assert_eq!(hit.author, AUTHOR);
    assert_eq!(hit.author_email, EMAIL);
    assert_eq!(hit.subject, "Merge the branch");
    assert_eq!(
        hit.refs,
        vec!["HEAD -> main".to_string(), "tag: v1".to_string()]
    );
    // A strict ISO 8601 date, exactly as Git prints it: the clock after a
    // `T`, then the offset the commit was made in — `+00:00`, or `Z` where
    // Git writes UTC that way, as the CI runners do.
    assert_eq!(hit.date_iso, worktree.git(&["log", "-1", "--format=%aI"]));
    let offset = &hit.date_iso[19..];
    assert!(
        offset == "Z" || (offset.len() == 6 && offset.starts_with(['+', '-'])),
        "{}",
        hit.date_iso
    );

    // A root commit has no parent and, undecorated, no ref.
    let hits = worktree
        .outcome(&SearchQuery {
            message: "Root of the history".into(),
            ..query()
        })
        .hits;
    assert_eq!(hits[0].oid, root);
    assert!(hits[0].parents.is_empty());
    assert!(hits[0].refs.is_empty());
}

#[test]
fn a_commit_only_another_branch_reaches_is_found_when_every_branch_is_searched() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "a\n", "First on main");
    worktree.git(&["checkout", "--quiet", "-b", "feature"]);
    worktree.commit_file("b.txt", "b\n", "Feature work");
    worktree.git(&["checkout", "--quiet", "main"]);
    worktree.commit_file("c.txt", "c\n", "Second on main");

    let message = SearchQuery {
        message: "Feature work".into(),
        ..query()
    };
    assert!(worktree.subjects(&message).is_empty());
    assert_eq!(
        worktree.subjects(&SearchQuery {
            all_branches: true,
            ..message
        }),
        ["Feature work"]
    );

    // The rest of the history is still there, newest first.
    assert_eq!(
        worktree.subjects(&SearchQuery {
            message: "on main".into(),
            all_branches: true,
            ..query()
        }),
        ["Second on main", "First on main"]
    );
}

#[test]
fn an_oid_is_found_by_a_prefix_and_in_full() {
    let worktree = Worktree::new();
    let first = worktree.commit_file("a.txt", "a\n", "First commit");
    let second = worktree.commit_file("b.txt", "b\n", "Second commit");

    // A prefix of either length, and the whole id, in capitals too.
    for oid in [
        first[..4].to_string(),
        first[..7].to_string(),
        first.clone(),
        first.to_uppercase(),
    ] {
        let hits = worktree
            .outcome(&SearchQuery {
                oid: oid.clone(),
                ..query()
            })
            .hits;
        assert_eq!(hits.len(), 1, "{oid}: {:?}", subjects_of(&hits));
        assert_eq!(hits[0].oid, first, "{oid}: {:?}", subjects_of(&hits));
    }
    assert_eq!(
        worktree
            .outcome(&SearchQuery {
                oid: second.clone(),
                ..query()
            })
            .hits[0]
            .subject,
        "Second commit"
    );

    // The other fields still apply to the commits the id resolved to.
    assert_eq!(
        worktree.subjects(&SearchQuery {
            oid: first.clone(),
            message: "First".into(),
            ..query()
        }),
        ["First commit"]
    );
    assert!(
        worktree
            .subjects(&SearchQuery {
                oid: first.clone(),
                message: "Second".into(),
                ..query()
            })
            .is_empty()
    );
    assert!(
        worktree
            .subjects(&SearchQuery {
                oid: first,
                author: "Grace".into(),
                ..query()
            })
            .is_empty()
    );
}

#[test]
fn an_oid_search_reports_the_commits_it_resolved_and_nothing_below_them() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "a\n", "First commit");
    worktree.commit_file("b.txt", "b\n", "Second commit");
    let newest = worktree.commit_file("c.txt", "c\n", "Third commit");

    // The walk does not descend from the id it was given: the two commits below
    // the newest one are reachable from it and still not reported.
    let hits = worktree
        .outcome(&SearchQuery {
            oid: newest,
            ..query()
        })
        .hits;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].subject, "Third commit");
}

#[test]
fn an_oid_that_is_not_a_hex_prefix_is_refused() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "a\n", "First commit");
    let head = worktree.head();
    let too_long = "a".repeat(65);

    for oid in [
        "abc",
        &head[..3],
        "zzzzzzz",
        "HEAD",
        "head~2",
        too_long.as_str(),
    ] {
        let error = search(
            &worktree.repo,
            &SearchQuery {
                oid: oid.to_string(),
                ..query()
            },
        )
        .unwrap_err();
        assert!(
            matches!(&error, SearchError::Oid(refused) if refused == oid),
            "{oid:?}: {error}"
        );
    }
    // A blank field is no filter at all, and not a refusal.
    assert_eq!(
        worktree.subjects(&SearchQuery {
            oid: "  ".into(),
            message: "First".into(),
            ..query()
        }),
        ["First commit"]
    );
}

#[test]
fn a_prefix_that_names_only_a_blob_finds_no_commit() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "a\n", "First commit");
    let blob = worktree.git(&["rev-parse", "HEAD:a.txt"]);
    assert_ne!(blob, worktree.head());

    // The object is there and it is not a commit, so there is nothing to walk.
    let outcome = worktree.outcome(&SearchQuery {
        oid: blob[..7].to_string(),
        ..query()
    });
    assert!(outcome.hits.is_empty(), "{:?}", outcome.hits);
    assert!(!outcome.truncated);
}

#[test]
fn an_oid_reachable_from_another_branch_alone_needs_every_branch() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "a\n", "First on main");
    worktree.git(&["checkout", "--quiet", "-b", "feature"]);
    let feature = worktree.commit_file("b.txt", "b\n", "Feature work");
    worktree.git(&["checkout", "--quiet", "main"]);

    let oid = SearchQuery {
        oid: feature[..7].to_string(),
        ..query()
    };
    assert!(worktree.subjects(&oid).is_empty());
    assert_eq!(
        worktree.subjects(&SearchQuery {
            all_branches: true,
            ..oid
        }),
        ["Feature work"]
    );
}

#[test]
fn a_path_is_found_at_every_depth_and_ignoring_case() {
    let worktree = Worktree::new();
    worktree.commit_file("src/team/foo/bar.rs", "one\n", "Deep path");
    worktree.commit_file("docs/foo/note.txt", "two\n", "Shallow path");
    worktree.commit_file("other.txt", "three\n", "No match");
    worktree.commit_file("a[b].txt", "four\n", "Bracket path");

    // A file name, at any depth, and a directory with the file below it.
    for (path, expected) in [
        ("bar.rs", vec!["Deep path"]),
        ("BAR.RS", vec!["Deep path"]),
        ("team/foo", vec!["Deep path"]),
        ("team/FOO/bar", vec!["Deep path"]),
        ("other.txt", vec!["No match"]),
    ] {
        assert_eq!(
            worktree.subjects(&SearchQuery {
                path: path.into(),
                ..query()
            }),
            expected,
            "{path}"
        );
    }
    // A directory name is part of the path of every file below it.
    assert_eq!(
        worktree.subjects(&SearchQuery {
            path: "FOO".into(),
            ..query()
        }),
        ["Shallow path", "Deep path"]
    );
    // A bracket is a bracket: the glob of the pathspec does not read it.
    assert_eq!(
        worktree.subjects(&SearchQuery {
            path: "a[b].txt".into(),
            ..query()
        }),
        ["Bracket path"]
    );
}

#[test]
fn a_path_that_is_nowhere_in_the_commit_is_no_hit() {
    let worktree = Worktree::new();
    worktree.commit_file("foo/note.txt", "one\n", "Only a note");

    // Nothing in that commit is called `bar`, so the search finds no commit —
    // while the file it did change is still found by its own name.
    assert!(
        worktree
            .subjects(&SearchQuery {
                path: "bar".into(),
                ..query()
            })
            .is_empty()
    );
    assert_eq!(
        worktree.subjects(&SearchQuery {
            path: "note.txt".into(),
            ..query()
        }),
        ["Only a note"]
    );
    assert_eq!(
        worktree.subjects(&SearchQuery {
            path: "foo/note".into(),
            ..query()
        }),
        ["Only a note"]
    );
}

#[test]
fn the_path_and_the_message_of_one_query_are_requirements() {
    let worktree = Worktree::new();
    worktree.commit_file("src/team/foo/bar.rs", "one\n", "Deep path");
    worktree.commit_file("docs/foo/note.txt", "two\n", "Shallow path");

    assert_eq!(
        worktree.subjects(&SearchQuery {
            path: "foo".into(),
            message: "Shallow".into(),
            ..query()
        }),
        ["Shallow path"]
    );
    assert!(
        worktree
            .subjects(&SearchQuery {
                path: "bar.rs".into(),
                message: "Shallow".into(),
                ..query()
            })
            .is_empty()
    );
}

#[test]
fn the_text_of_a_patch_is_matched_literally() {
    let worktree = Worktree::new();
    worktree.commit_file(
        "lib.txt",
        "mod foo.rs; // see (a|b)\n",
        "Literal punctuation",
    );
    worktree.commit_file("plain.txt", "either a or b\n", "Alternation bait");

    // `foo.rs` as the text it is, not as the regular expression `foo<anything>rs`.
    assert_eq!(
        worktree.subjects(&SearchQuery {
            diff: "foo.rs".into(),
            ..query()
        }),
        ["Literal punctuation"]
    );
    // `(a|b)` as the text it is: as a regular expression it would be an
    // alternative, and it would find the commit that only holds an `a`.
    assert_eq!(
        worktree.subjects(&SearchQuery {
            diff: "(a|b)".into(),
            ..query()
        }),
        ["Literal punctuation"]
    );
    // The rest of the patch, and its case.
    for diff in ["// see", "MOD FOO.RS"] {
        assert_eq!(
            worktree.subjects(&SearchQuery {
                diff: diff.into(),
                ..query()
            }),
            ["Literal punctuation"],
            "{diff}"
        );
    }
    assert!(
        worktree
            .subjects(&SearchQuery {
                diff: "nothing.rs".into(),
                ..query()
            })
            .is_empty()
    );
}

#[test]
fn a_limit_cuts_the_hits_and_says_so() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "a\n", "Add one");
    worktree.commit_file("b.txt", "b\n", "Add two");
    worktree.commit_file("c.txt", "c\n", "Add three");

    let outcome = worktree.outcome(&SearchQuery {
        message: "Add".into(),
        limit: 2,
        ..SearchQuery::default()
    });
    assert_eq!(outcome.hits.len(), 2);
    assert!(outcome.truncated);
    assert_eq!(outcome.hits[0].subject, "Add three");
    assert_eq!(outcome.hits[1].subject, "Add two");

    // A limit the hits fit into reports nothing cut, and the largest one works.
    for limit in [3, MAX_HITS] {
        let outcome = worktree.outcome(&SearchQuery {
            message: "Add".into(),
            limit,
            ..SearchQuery::default()
        });
        assert_eq!(outcome.hits.len(), 3, "limit {limit}");
        assert!(!outcome.truncated, "limit {limit}");
    }
}

#[test]
fn a_limit_out_of_range_is_refused() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "a\n", "Add one");

    for limit in [0, MAX_HITS + 1] {
        let error = search(
            &worktree.repo,
            &SearchQuery {
                message: "Add".into(),
                limit,
                ..SearchQuery::default()
            },
        )
        .unwrap_err();
        assert!(
            matches!(&error, SearchError::Limit(refused) if *refused == limit),
            "{limit}: {error}"
        );
    }
}

#[test]
fn a_query_that_asks_for_nothing_is_refused() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "a\n", "Add one");

    let asked = [
        query(),
        SearchQuery {
            message: " \t ".into(),
            author: "  ".into(),
            path: "\n".into(),
            diff: " ".into(),
            oid: "  ".into(),
            all_branches: true,
            ..query()
        },
    ];
    for query in &asked {
        let error = search(&worktree.repo, query).unwrap_err();
        assert!(matches!(error, SearchError::Empty), "{error}");
        assert_eq!(
            error.to_string(),
            "A search needs text in at least one field; no Git command was run"
        );
    }
}

#[test]
fn a_repository_without_a_commit_searches_to_nothing() {
    let fixture = Fixture::repo();
    let repo = fixture.path().join("repo");

    for all_branches in [false, true] {
        let outcome = search(
            &repo,
            &SearchQuery {
                message: "anything".into(),
                all_branches,
                ..query()
            },
        )
        .unwrap();
        assert!(outcome.hits.is_empty(), "{all_branches}");
        assert!(!outcome.truncated, "{all_branches}");
    }
    // An object id is resolved against nothing, which is no hit either.
    assert!(
        search(
            &repo,
            &SearchQuery {
                oid: "abcdef0".into(),
                all_branches: true,
                ..query()
            }
        )
        .unwrap()
        .hits
        .is_empty()
    );
}

#[test]
fn a_directory_outside_every_repository_is_an_error() {
    let fixture = Fixture::empty();
    let plain = fixture.path().join("plain");
    fs::create_dir(&plain).unwrap();

    let error = search(
        &plain,
        &SearchQuery {
            message: "anything".into(),
            ..query()
        },
    )
    .unwrap_err();
    assert!(matches!(error, SearchError::Git(_)), "{error}");
    // The reason is Git's own, so the client has something to show.
    assert!(
        error.to_string().contains("not a git repository"),
        "{error}"
    );
}

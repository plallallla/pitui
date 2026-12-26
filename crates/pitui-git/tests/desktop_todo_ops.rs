//! Integration tests for the interactive rebase of the desktop client, all
//! against throwaway repositories on disk: the plan — which commits Git would
//! replay, from an upstream, a commit or the root, which of them are pushed and
//! which branches point into the range — the todo this client writes in place
//! of Git's own through helper scripts, the run read back from the repository,
//! never from an exit status, and what `check` finds afterwards. What is
//! refused before Git runs leaves no backup behind; what Git refuses leaves
//! the branch where it was.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use pitui_core::CommitHash;
use pitui_git::desktop::sync_ops::Autostash;
use pitui_git::desktop::todo_ops::{
    Base, CheckedGroup, InteractiveRebase, PlanRequest, RebaseOutcome, TodoCheck, TodoCommit,
    TodoError, TodoPlan, TodoProblem, TodoStep, TodoVerb, check, plan, run, write_todo,
};
use pitui_git::desktop::{Progress, probe};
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

/// The `file://` address of a repository on disk, as the dialogs take it.
fn file_url(path: &Path) -> String {
    let path = path.to_string_lossy().replace('\\', "/");
    if path.starts_with('/') {
        format!("file://{path}")
    } else {
        format!("file:///{path}")
    }
}

/// The first eight characters of an id, as this client abbreviates one.
fn eight(oid: &CommitHash) -> String {
    oid.0[..8].to_string()
}

/// A throwaway repository in `<temp>/repo` with two files committed on `main`
/// and no remote, and a directory for the helper scripts in `<temp>/helpers`:
/// a rebase never leaves the repository. The Git of the fixture runs with an
/// empty configuration of its own; the boundary under test runs with this
/// process's, so the repository configures what a host could otherwise
/// decide — line endings, signing, identity.
struct Repo {
    _temp: TempDir,
    config: PathBuf,
    path: PathBuf,
}

impl Repo {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("gitconfig");
        fs::write(&config, "").unwrap();
        let path = temp.path().join("repo");
        fs::create_dir_all(&path).unwrap();
        let repository = Self {
            _temp: temp,
            config,
            path,
        };
        repository.git(&["init", "--quiet", "-b", "main"]);
        // The files a test writes are the same bytes everywhere, so a fixture
        // reads back identically on macOS and on Windows.
        repository.git(&["config", "core.autocrlf", "false"]);
        repository.git(&["config", "user.name", AUTHOR]);
        repository.git(&["config", "user.email", EMAIL]);
        repository.git(&["config", "commit.gpgsign", "false"]);
        repository.write("a.txt", "base\n");
        repository.write("b.txt", "b\n");
        repository.commit("initial", &["a.txt", "b.txt"]);
        repository
    }

    /// The Git process of the fixture: an empty configuration of its own, and
    /// neither a repository nor an identity of the caller's environment.
    fn command(&self, directory: &Path) -> Command {
        let mut command = Command::new("git");
        command
            .current_dir(directory)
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
        self.git_in(&self.path, args)
    }

    /// Git in another directory of the temp dir, for the bare origin.
    fn git_in(&self, directory: &Path, args: &[&str]) -> String {
        let output = self
            .command(directory)
            .args(args)
            .output()
            .expect("git executable to run");
        assert!(
            output.status.success(),
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_string()
    }

    /// Runs Git where a failure is part of the fixture, for example a merge that
    /// is meant to stop on a conflict.
    fn attempt(&self, args: &[&str]) -> Output {
        self.command(&self.path).args(args).output().unwrap()
    }

    fn write(&self, name: &str, contents: &str) {
        let path = self.path.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.path.join(name)).unwrap()
    }

    fn exists(&self, name: &str) -> bool {
        self.path.join(name).exists()
    }

    fn stage(&self, paths: &[&str]) {
        let mut add = vec!["add", "--"];
        add.extend_from_slice(paths);
        self.git(&add);
    }

    /// A fixture commit of the files named, with the identity of the
    /// repository; the new `HEAD`.
    fn commit(&self, message: &str, paths: &[&str]) -> CommitHash {
        self.stage(paths);
        self.git(&["commit", "--quiet", "-m", message]);
        self.head()
    }

    fn head(&self) -> CommitHash {
        CommitHash(self.git(&["rev-parse", "HEAD"]))
    }

    /// The commit a branch points at.
    fn tip(&self, branch: &str) -> CommitHash {
        CommitHash(self.git(&["rev-parse", "--verify", &format!("refs/heads/{branch}")]))
    }

    fn branch(&self) -> String {
        self.git(&["branch", "--show-current"])
    }

    fn has_branch(&self, name: &str) -> bool {
        self.attempt(&[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{name}"),
        ])
        .status
        .success()
    }

    fn checkout(&self, branch: &str) {
        self.git(&["checkout", "--quiet", branch]);
    }

    /// The subject of a commit.
    fn subject(&self, oid: &CommitHash) -> String {
        self.git(&["log", "-1", "--format=%s", &oid.0])
    }

    /// The whole message of a commit as Git stores it, without the newline
    /// Git ends it with.
    fn message(&self, oid: &CommitHash) -> String {
        self.git(&["log", "-1", "--format=%B", &oid.0])
    }

    /// The two status letters of one path, leading spaces kept; empty when the
    /// path has no change to report.
    fn state_of(&self, name: &str) -> String {
        self.git(&["status", "--porcelain", "--untracked-files=all"])
            .lines()
            .find(|line| line.ends_with(&format!(" {name}")))
            .map_or_else(String::new, |line| {
                line.get(..2).unwrap_or_default().to_string()
            })
    }

    /// The porcelain status with untracked files, leading spaces kept: they are
    /// the state.
    fn status(&self) -> String {
        self.git(&["status", "--porcelain", "--untracked-files=all"])
    }

    /// The unmerged paths of the index, as Git lists them.
    fn unmerged(&self) -> Vec<String> {
        self.git(&["diff", "--name-only", "--diff-filter=U"])
            .lines()
            .map(|line| line.trim().to_string())
            .filter(|line| !line.is_empty())
            .collect()
    }

    /// Abbreviated the way Git abbreviates `oid` in this repository.
    fn short(&self, oid: &CommitHash) -> String {
        self.git(&["rev-parse", "--short", &oid.0])
    }

    /// One commit on `main` per subject, each adding a file named after it, so
    /// that a reorder of them never conflicts. The commits, oldest first.
    fn series(&self, subjects: &[&str]) -> Vec<CommitHash> {
        subjects
            .iter()
            .map(|subject| {
                self.write(&format!("{subject}.txt"), &format!("{subject}\n"));
                self.commit(subject, &[&format!("{subject}.txt")])
            })
            .collect()
    }

    /// Three commits on `main` that each rewrite `a.txt` in turn, so that a
    /// reorder of them conflicts. The commits, oldest first.
    fn rewrites(&self) -> Vec<CommitHash> {
        ["one", "two", "three"]
            .iter()
            .map(|text| {
                self.write("a.txt", &format!("{text}\n"));
                self.commit(&format!("a {text}"), &["a.txt"])
            })
            .collect()
    }

    /// A bare `origin` in `<temp>/origin.git` over `file://` as the remote of
    /// the repository.
    fn with_origin(&self) {
        let origin = self._temp.path().join("origin.git");
        let location = origin.to_string_lossy().to_string();
        self.git_in(
            self._temp.path(),
            &["init", "--quiet", "--bare", "-b", "main", &location],
        );
        let url = file_url(&origin);
        self.git(&["remote", "add", "origin", &url]);
    }

    /// Pushes `main` to the origin, which becomes its upstream the first time.
    fn publish(&self) {
        self.git(&["push", "--quiet", "--set-upstream", "origin", "main"]);
    }

    /// The directory the helper scripts go into, created.
    fn helpers(&self) -> PathBuf {
        let directory = self._temp.path().join("helpers");
        fs::create_dir_all(&directory).unwrap();
        directory
    }

    /// `side` branching off `main` with one commit of its own; leaves `main`
    /// checked out. The commit `side` points at.
    fn ahead(&self) -> CommitHash {
        self.git(&["checkout", "--quiet", "-b", "side"]);
        self.write("side.txt", "side\n");
        let side = self.commit("side adds a file", &["side.txt"]);
        self.checkout("main");
        side
    }

    /// `side` and `main` each add a commit off the same base and disagree on
    /// `a.txt`, so merging `side` into `main` stops on a conflict; leaves `main`
    /// checked out. The commit `side` points at.
    fn diverge(&self) -> CommitHash {
        self.git(&["checkout", "--quiet", "-b", "side"]);
        self.write("a.txt", "theirs\n");
        self.write("d.txt", "d\n");
        let side = self.commit("side rewrites a", &["a.txt", "d.txt"]);
        self.checkout("main");
        self.write("a.txt", "ours\n");
        self.write("e.txt", "e\n");
        self.commit("main rewrites a", &["a.txt", "e.txt"]);
        side
    }

    /// Stops a merge of `side` into `main` on the conflict of `a.txt`, as the
    /// client finds it. The commit `side` points at.
    fn stop_on_conflict(&self) -> CommitHash {
        let side = self.diverge();
        self.attempt(&["merge", "--no-edit", "--no-autostash", "--", &side.0]);
        assert_eq!(self.unmerged(), ["a.txt"]);
        side
    }
}

/// The plan of `base` for whatever `HEAD` names.
fn plan_of(repo: &Repo, base: Base) -> Result<TodoPlan, TodoError> {
    plan(&repo.path, &PlanRequest { branch: None, base })
}

/// The commit of the plan by its subject.
fn listed<'a>(plan: &'a TodoPlan, subject: &str) -> &'a TodoCommit {
    plan.commits
        .iter()
        .find(|commit| commit.subject == subject)
        .unwrap_or_else(|| panic!("the plan does not list {subject:?}"))
}

/// The subjects of the plan's commits, oldest first.
fn subjects(plan: &TodoPlan) -> Vec<String> {
    plan.commits
        .iter()
        .map(|commit| commit.subject.clone())
        .collect()
}

/// Steps with the verbs named, over the plan's commits in order.
fn steps(plan: &TodoPlan, verbs: &[TodoVerb]) -> Vec<TodoStep> {
    plan.commits
        .iter()
        .zip(verbs)
        .map(|(commit, verb)| TodoStep {
            verb: *verb,
            oid: commit.oid.clone(),
        })
        .collect()
}

/// The plan's commits in the order named, as picks.
fn picks(plan: &TodoPlan, order: &[&str]) -> Vec<TodoStep> {
    order
        .iter()
        .map(|subject| TodoStep {
            verb: TodoVerb::Pick,
            oid: listed(plan, subject).oid.clone(),
        })
        .collect()
}

/// A run of `steps` with every message left to Git, no autostash, no
/// `--update-refs`, and a backup branch asked for; the messages of the steps
/// that ask for one are set by the test.
fn rebase(plan: &TodoPlan, steps: Vec<TodoStep>) -> InteractiveRebase {
    InteractiveRebase {
        plan: plan.clone(),
        onto: None,
        messages: vec![String::new(); steps.len()],
        steps,
        update_refs: false,
        autostash: false,
        backup: Some("pitui-backup".to_string()),
    }
}

/// What `check` makes of the run, which has to match the todo.
fn checked(repo: &Repo, request: &InteractiveRebase, to: &CommitHash) -> TodoCheck {
    let check = check(
        &repo.path,
        &request.plan,
        &request.steps,
        &request.messages,
        to,
    )
    .unwrap();
    assert!(check.count_matches, "{check:?}");
    assert!(check.parents_linear, "{check:?}");
    check
}

/// The subject expected of a group and the one Git wrote.
fn written(group: &CheckedGroup) -> (String, String) {
    let actual = group
        .actual
        .as_ref()
        .unwrap_or_else(|| panic!("Git made no commit of {:?}", group.originals));
    (group.expected_subject.clone(), actual.subject.clone())
}

/// The command a refusal names.
const REBASE: &str =
    "git rebase -i [--root] [--onto <onto>] [--update-refs] [--autostash] -- <base> [<branch>]";

#[test]
fn a_plan_from_the_upstream_lists_the_unpushed_commits_oldest_first() {
    let repo = Repo::new();
    repo.with_origin();
    let pushed = repo.series(&["c1", "c2"]);
    repo.publish();
    // Everything is pushed: there is nothing to rebase.
    assert_eq!(plan_of(&repo, Base::Upstream), Err(TodoError::NothingToDo));
    let local = repo.series(&["c3", "c4"]);
    let plan = plan_of(&repo, Base::Upstream).unwrap();
    assert_eq!(plan.branch.as_deref(), Some("main"));
    assert_eq!(plan.base, Some(pushed[1].clone()));
    assert_eq!(plan.onto, plan.base);
    assert_eq!(plan.onto_name, "origin/main");
    assert_eq!(plan.tip, local[1]);
    assert_eq!(subjects(&plan), ["c3", "c4"]);
    assert_eq!(plan.commits[0].oid, local[0]);
    assert_eq!(plan.commits[0].short, repo.short(&local[0]));
    assert!(!plan.commits[0].published);
    assert!(plan.commits[0].refs.is_empty());
    assert!(!plan.commits[1].published);
    assert_eq!(plan.commits[1].refs, vec!["main".to_string()]);
    assert!(plan.dependents.is_empty());
}

#[test]
fn a_plan_names_the_pushed_commits_and_the_branches_pointing_into_the_range() {
    let repo = Repo::new();
    repo.with_origin();
    let pushed = repo.series(&["c1", "c2"]);
    repo.publish();
    repo.git(&["branch", "topic", &pushed[1].0]);
    repo.series(&["c3", "c4"]);
    let plan = plan_of(&repo, Base::Commit(pushed[0].clone())).unwrap();
    assert_eq!(subjects(&plan), ["c2", "c3", "c4"]);
    assert_eq!(plan.onto_name, eight(&pushed[0]));
    // The first commit of the range is the pushed tip, and `topic` points at it.
    assert!(plan.commits[0].published);
    assert_eq!(
        plan.commits[0].refs,
        ["topic".to_string(), "origin/main".to_string()]
    );
    assert!(!plan.commits[1].published);
    assert!(plan.commits[1].refs.is_empty());
    assert!(!plan.commits[2].published);
    assert_eq!(plan.commits[2].refs, vec!["main".to_string()]);
    assert_eq!(plan.dependents, vec!["topic".to_string()]);
}

#[test]
fn a_plan_from_a_commit_or_the_root_names_its_base_and_a_detached_head_has_no_upstream() {
    let repo = Repo::new();
    let commits = repo.series(&["c1", "c2", "c3"]);
    let by_commit = plan_of(&repo, Base::Commit(commits[0].clone())).unwrap();
    assert_eq!(by_commit.base, Some(commits[0].clone()));
    assert_eq!(by_commit.onto, by_commit.base);
    assert_eq!(subjects(&by_commit), ["c2", "c3"]);
    let root = plan_of(&repo, Base::Root).unwrap();
    assert_eq!(root.base, None);
    assert_eq!(root.onto, None);
    assert_eq!(root.onto_name, "");
    assert_eq!(subjects(&root), ["initial", "c1", "c2", "c3"]);
    assert_eq!(root.tip, commits[2]);
    // Detached, `HEAD` has no upstream to plan from, and a commit still does.
    repo.git(&["checkout", "--quiet", "--detach", &commits[2].0]);
    assert_eq!(
        plan_of(&repo, Base::Upstream),
        Err(TodoError::NoUpstream {
            branch: "HEAD".to_string()
        })
    );
    let detached = plan_of(&repo, Base::Commit(commits[0].clone())).unwrap();
    assert_eq!(detached.branch, None);
    assert_eq!(subjects(&detached), ["c2", "c3"]);
    // A branch named while `HEAD` is detached is planned by the branch.
    let named = plan(
        &repo.path,
        &PlanRequest {
            branch: Some("main".to_string()),
            base: Base::Commit(commits[0].clone()),
        },
    )
    .unwrap();
    assert_eq!(named.branch.as_deref(), Some("main"));
    assert_eq!(subjects(&named), ["c2", "c3"]);
}

#[test]
fn a_branch_without_an_upstream_a_base_that_is_not_an_ancestor_and_an_empty_range_are_refused() {
    let repo = Repo::new();
    let commits = repo.series(&["c1", "c2"]);
    assert_eq!(
        plan_of(&repo, Base::Upstream),
        Err(TodoError::NoUpstream {
            branch: "main".to_string()
        })
    );
    let side = repo.ahead();
    assert_eq!(
        plan_of(&repo, Base::Commit(side.clone())),
        Err(TodoError::NotAncestor {
            base: eight(&side),
            branch: "main".to_string()
        })
    );
    assert_eq!(
        plan_of(&repo, Base::Commit(commits[1].clone())),
        Err(TodoError::NothingToDo)
    );
    // An id that is not a full one never reaches Git; a full one of no commit
    // is Git's to say.
    assert!(matches!(
        plan_of(&repo, Base::Commit(CommitHash("abc".to_string()))),
        Err(TodoError::Options(_))
    ));
    let missing = "0123456789abcdef0123456789abcdef01234567";
    assert!(matches!(
        plan_of(&repo, Base::Commit(CommitHash(missing.to_string()))),
        Err(TodoError::Unknown(_))
    ));
    assert!(matches!(
        plan(
            &repo.path,
            &PlanRequest {
                branch: Some("refs/heads/main".to_string()),
                base: Base::Root,
            }
        ),
        Err(TodoError::Options(_))
    ));
    assert!(matches!(
        plan(
            &repo.path,
            &PlanRequest {
                branch: Some("no-such-branch".to_string()),
                base: Base::Root,
            }
        ),
        Err(TodoError::Unknown(_))
    ));
}

#[test]
fn a_range_with_a_merge_commit_is_refused_by_name() {
    let repo = Repo::new();
    let commits = repo.series(&["c1", "c2"]);
    repo.ahead();
    // `main` moves too, so the merge makes a commit instead of fast-forwarding.
    repo.series(&["m1"]);
    repo.git(&["merge", "--quiet", "--no-edit", "--no-autostash", "side"]);
    let merge = repo.head();
    assert_eq!(repo.subject(&merge), "Merge branch 'side'");
    assert_eq!(
        plan_of(&repo, Base::Commit(commits[0].clone())),
        Err(TodoError::MergeCommits {
            commits: vec![(repo.short(&merge), "Merge branch 'side'".to_string())]
        })
    );
}

#[test]
fn a_plain_run_keeps_every_commit_creates_the_backup_and_reports_what_git_said() {
    let repo = Repo::new();
    let commits = repo.series(&["c1", "c2", "c3"]);
    let plan = plan_of(&repo, Base::Commit(commits[0].clone())).unwrap();
    let request = rebase(&plan, steps(&plan, &[TodoVerb::Pick, TodoVerb::Pick]));
    let report = run(&repo.path, &request, &repo.helpers()).unwrap();
    // A todo that changes nothing fast-forwards: the same commits, by id.
    assert_eq!(report.from, commits[2]);
    assert_eq!(report.to, commits[2]);
    assert_eq!(report.outcome, RebaseOutcome::Finished { rebuilt: 2 });
    assert_eq!(report.backup.as_deref(), Some("pitui-backup"));
    assert_eq!(repo.tip("pitui-backup"), commits[2]);
    assert!(
        report.said.contains("Successfully rebased"),
        "{}",
        report.said
    );
    assert_eq!(report.autostash, Autostash::NotNeeded);
    assert_eq!(repo.head(), commits[2]);
    assert_eq!(repo.status(), "");
    let check = checked(&repo, &request, &report.to);
    assert_eq!(check.groups.len(), 2);
    for (group, subject) in check.groups.iter().zip(["c2", "c3"]) {
        assert_eq!(written(group), (subject.to_string(), subject.to_string()));
        let actual = group.actual.as_ref().unwrap();
        assert!(actual.same_tree_as_first);
        assert!(actual.differing_paths.is_empty());
    }
    assert!(check.dependents.is_empty());
    assert_eq!(probe(&repo.path).unwrap(), Progress::None);
}

#[test]
fn a_reorder_moves_a_commit_and_check_names_the_trees_that_differ() {
    let repo = Repo::new();
    let commits = repo.series(&["c1", "c2", "c3"]);
    let plan = plan_of(&repo, Base::Commit(commits[0].clone())).unwrap();
    let request = rebase(&plan, picks(&plan, &["c3", "c2"]));
    let report = run(&repo.path, &request, &repo.helpers()).unwrap();
    assert_eq!(report.outcome, RebaseOutcome::Finished { rebuilt: 2 });
    assert_eq!(repo.subject(&report.to), "c2");
    assert_eq!(
        repo.subject(&CommitHash(repo.git(&["rev-parse", "HEAD~1"]))),
        "c3"
    );
    assert_eq!(repo.read("c2.txt"), "c2\n");
    assert_eq!(repo.read("c3.txt"), "c3\n");
    let check = checked(&repo, &request, &report.to);
    assert_eq!(check.groups.len(), 2);
    let first = check.groups[0].actual.as_ref().unwrap();
    let second = check.groups[1].actual.as_ref().unwrap();
    let replayed = CommitHash(repo.git(&["rev-parse", "HEAD~1"]));
    assert_eq!(
        (
            first.subject.as_str(),
            second.subject.as_str(),
            first.oid.clone(),
            second.oid.clone()
        ),
        ("c3", "c2", replayed, report.to)
    );
    // Each commit has the other's file where the original had none.
    assert!(!first.same_tree_as_first);
    assert!(!second.same_tree_as_first);
    assert_eq!(first.differing_paths, ["c2.txt"]);
    assert_eq!(second.differing_paths, ["c3.txt"]);
}

#[test]
fn a_drop_leaves_its_commit_out_and_its_dependent_where_it_was() {
    let repo = Repo::new();
    let commits = repo.series(&["c1", "c2", "c3"]);
    repo.git(&["branch", "topic", &commits[1].0]);
    let plan = plan_of(&repo, Base::Commit(commits[0].clone())).unwrap();
    assert_eq!(plan.dependents, vec!["topic".to_string()]);
    let request = rebase(&plan, steps(&plan, &[TodoVerb::Pick, TodoVerb::Drop]));
    let report = run(&repo.path, &request, &repo.helpers()).unwrap();
    assert_eq!(report.outcome, RebaseOutcome::Finished { rebuilt: 1 });
    assert_eq!(repo.subject(&report.to), "c2");
    assert!(!repo.exists("c3.txt"));
    assert_eq!(repo.tip("topic"), commits[1]);
    assert_eq!(repo.tip("pitui-backup"), commits[2]);
    let check = checked(&repo, &request, &report.to);
    assert_eq!(check.groups.len(), 2);
    assert_eq!(
        written(&check.groups[0]),
        ("c2".to_string(), "c2".to_string())
    );
    assert_eq!(check.groups[1].verb, TodoVerb::Drop);
    assert!(check.groups[1].actual.is_none());
    assert_eq!(check.dependents.len(), 1);
    assert_eq!(check.dependents[0].name, "topic");
    assert_eq!(check.dependents[0].from, Some(commits[1].clone()));
    assert_eq!(check.dependents[0].to, Some(commits[1].clone()));
}

#[test]
fn a_squash_and_a_fixup_fold_into_the_commit_before_them_with_the_message_served() {
    let repo = Repo::new();
    let commits = repo.series(&["c1", "c2", "c3", "c4"]);
    let plan = plan_of(&repo, Base::Commit(commits[0].clone())).unwrap();
    let mut request = rebase(
        &plan,
        steps(&plan, &[TodoVerb::Pick, TodoVerb::Squash, TodoVerb::Fixup]),
    );
    // The squash asks for a message; the fixup throws its own away.
    request.messages[1] = "folded\n\nbody".to_string();
    let report = run(&repo.path, &request, &repo.helpers()).unwrap();
    assert_eq!(report.outcome, RebaseOutcome::Finished { rebuilt: 1 });
    assert_eq!(repo.message(&report.to), "folded\n\nbody");
    assert!(repo.exists("c2.txt") && repo.exists("c3.txt") && repo.exists("c4.txt"));
    let check = checked(&repo, &request, &report.to);
    assert_eq!(check.groups.len(), 1);
    let group = &check.groups[0];
    assert_eq!(group.verb, TodoVerb::Pick);
    assert_eq!(group.originals, commits[1..].to_vec());
    assert_eq!(written(group), ("folded".to_string(), "folded".to_string()));
    // The commit has the content of every folded change, so its tree is the
    // last original's.
    let actual = group.actual.as_ref().unwrap();
    assert!(actual.same_tree_as_first);
    assert_eq!(actual.oid, report.to);
}

#[test]
fn a_reword_gets_its_message_from_the_helper() {
    let repo = Repo::new();
    let commits = repo.series(&["c1", "c2", "c3"]);
    let plan = plan_of(&repo, Base::Commit(commits[0].clone())).unwrap();
    let mut request = rebase(&plan, steps(&plan, &[TodoVerb::Reword, TodoVerb::Pick]));
    request.messages[0] = "renamed\n\nnew body".to_string();
    let report = run(&repo.path, &request, &repo.helpers()).unwrap();
    assert_eq!(report.outcome, RebaseOutcome::Finished { rebuilt: 2 });
    let second = CommitHash(repo.git(&["rev-parse", "HEAD~1"]));
    assert_eq!(repo.message(&second), "renamed\n\nnew body");
    assert_eq!(repo.subject(&report.to), "c3");
    let check = checked(&repo, &request, &report.to);
    assert_eq!(
        written(&check.groups[0]),
        ("renamed".to_string(), "renamed".to_string())
    );
    assert!(check.groups[0].actual.as_ref().unwrap().same_tree_as_first);
    assert_eq!(
        written(&check.groups[1]),
        ("c3".to_string(), "c3".to_string())
    );
}

#[test]
fn an_edit_stops_the_rebase_at_the_commit_and_git_carries_it_on() {
    let repo = Repo::new();
    let commits = repo.series(&["c1", "c2", "c3", "c4"]);
    let plan = plan_of(&repo, Base::Commit(commits[0].clone())).unwrap();
    let request = rebase(
        &plan,
        steps(&plan, &[TodoVerb::Pick, TodoVerb::Edit, TodoVerb::Pick]),
    );
    let report = run(&repo.path, &request, &repo.helpers()).unwrap();
    assert_eq!(
        report.outcome,
        RebaseOutcome::Stopped {
            at: commits[2].clone(),
            step: 2,
            remaining: 1,
            conflicts: Vec::new(),
        }
    );
    assert_eq!(report.to, repo.head());
    assert_eq!(repo.subject(&report.to), "c3");
    assert_eq!(repo.tip("pitui-backup"), commits[3]);
    assert_eq!(repo.status(), "");
    assert!(repo.unmerged().is_empty());
    assert!(matches!(probe(&repo.path).unwrap(), Progress::Running(_)));
    // Git's own `--continue` finishes what the client's dialog would.
    repo.git(&["rebase", "--continue"]);
    assert_eq!(probe(&repo.path).unwrap(), Progress::None);
    assert_eq!(repo.subject(&repo.head()), "c4");
}

#[test]
fn a_conflict_stops_the_rebase_with_the_path_unmerged_and_an_abort_restores_the_tip() {
    let repo = Repo::new();
    let commits = repo.rewrites();
    let initial = CommitHash(repo.git(&["rev-parse", "HEAD~3"]));
    let plan = plan_of(&repo, Base::Commit(initial)).unwrap();
    let request = rebase(&plan, picks(&plan, &["a three", "a two", "a one"]));
    let report = run(&repo.path, &request, &repo.helpers()).unwrap();
    assert_eq!(
        report.outcome,
        RebaseOutcome::Stopped {
            at: commits[2].clone(),
            step: 1,
            remaining: 2,
            conflicts: vec!["a.txt".to_string()],
        }
    );
    assert_eq!(repo.unmerged(), ["a.txt"]);
    assert_eq!(repo.state_of("a.txt"), "UU");
    assert_eq!(repo.tip("pitui-backup"), commits[2]);
    assert_eq!(report.autostash, Autostash::NotNeeded);
    repo.git(&["rebase", "--abort"]);
    assert_eq!(repo.head(), commits[2]);
    assert_eq!(repo.status(), "");
}

#[test]
fn a_dirty_tree_is_refused_by_git_and_nothing_moves_but_the_backup_is_there() {
    let repo = Repo::new();
    let commits = repo.series(&["c1", "c2", "c3"]);
    let plan = plan_of(&repo, Base::Commit(commits[0].clone())).unwrap();
    let request = rebase(&plan, picks(&plan, &["c3", "c2"]));
    repo.write("a.txt", "unstaged\n");
    let error = run(&repo.path, &request, &repo.helpers()).unwrap_err();
    match &error {
        TodoError::Refused { command, stderr } => {
            assert_eq!(command, REBASE);
            assert!(stderr.contains("unstaged changes"), "{stderr}");
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert_eq!(repo.head(), commits[2]);
    assert_eq!(repo.read("a.txt"), "unstaged\n");
    // The backup was made before Git ran, and stays.
    assert_eq!(repo.tip("pitui-backup"), commits[2]);
    assert_eq!(probe(&repo.path).unwrap(), Progress::None);
}

#[test]
fn an_autostash_puts_the_uncommitted_changes_back() {
    let repo = Repo::new();
    let commits = repo.series(&["c1", "c2", "c3"]);
    let plan = plan_of(&repo, Base::Commit(commits[0].clone())).unwrap();
    let mut request = rebase(&plan, picks(&plan, &["c3", "c2"]));
    request.autostash = true;
    repo.write("a.txt", "unstaged\n");
    let report = run(&repo.path, &request, &repo.helpers()).unwrap();
    assert_eq!(report.outcome, RebaseOutcome::Finished { rebuilt: 2 });
    assert_eq!(report.autostash, Autostash::Applied);
    assert!(report.said.contains("Applied autostash"), "{}", report.said);
    assert_eq!(repo.read("a.txt"), "unstaged\n");
    assert_eq!(repo.state_of("a.txt"), " M");
}

#[test]
fn a_todo_git_could_not_run_is_refused_before_anything_is_created() {
    let repo = Repo::new();
    let commits = repo.series(&["c1", "c2", "c3"]);
    let plan = plan_of(&repo, Base::Commit(commits[0].clone())).unwrap();
    let helpers = repo.helpers();
    let cases: Vec<(Vec<TodoStep>, TodoProblem)> = vec![
        (vec![], TodoProblem::Empty),
        (
            steps(&plan, &[TodoVerb::Drop, TodoVerb::Drop]),
            TodoProblem::AllDropped,
        ),
        (
            steps(&plan, &[TodoVerb::Squash, TodoVerb::Pick]),
            TodoProblem::FirstFolds { index: 0 },
        ),
        (
            steps(&plan, &[TodoVerb::Drop, TodoVerb::Squash]),
            TodoProblem::FirstFolds { index: 1 },
        ),
        (
            picks(&plan, &["c2", "c2"]),
            TodoProblem::Duplicate {
                short: eight(&commits[1]),
            },
        ),
    ];
    for (steps, problem) in cases {
        let error = run(&repo.path, &rebase(&plan, steps), &helpers).unwrap_err();
        assert_eq!(error, TodoError::Problem(problem), "{error}");
    }
    // A squash with no message.
    let mut request = rebase(&plan, steps(&plan, &[TodoVerb::Pick, TodoVerb::Squash]));
    request.messages[1] = "  \n".to_string();
    assert_eq!(
        run(&repo.path, &request, &helpers).unwrap_err(),
        TodoError::Problem(TodoProblem::MessageMissing { index: 1 })
    );
    // More messages than steps.
    let mut request = rebase(&plan, steps(&plan, &[TodoVerb::Pick, TodoVerb::Pick]));
    request.messages.push("extra".to_string());
    assert_eq!(
        run(&repo.path, &request, &helpers).unwrap_err(),
        TodoError::Problem(TodoProblem::MessageExtra)
    );
    // A step that is no commit id is one Git could not replay.
    assert_eq!(
        write_todo(
            &[TodoStep {
                verb: TodoVerb::Pick,
                oid: CommitHash("abc".to_string()),
            }],
            &[],
            &[]
        ),
        Err(TodoProblem::NotAnOid { index: 0 })
    );
    // A step the plan does not list — the base, here — is refused before the
    // todo is read.
    let mut request = rebase(&plan, steps(&plan, &[TodoVerb::Pick, TodoVerb::Pick]));
    request.steps.push(TodoStep {
        verb: TodoVerb::Pick,
        oid: commits[0].clone(),
    });
    assert!(matches!(
        run(&repo.path, &request, &helpers).unwrap_err(),
        TodoError::Options(_)
    ));
    assert_eq!(repo.head(), commits[2]);
    assert!(!repo.has_branch("pitui-backup"));
    assert_eq!(probe(&repo.path).unwrap(), Progress::None);
}

#[test]
fn an_operation_in_progress_refuses_the_rebase_before_anything_is_created() {
    let repo = Repo::new();
    let commits = repo.series(&["c1", "c2"]);
    let plan = plan_of(&repo, Base::Commit(commits[0].clone())).unwrap();
    let helpers = repo.helpers();
    repo.stop_on_conflict();
    let error = run(
        &repo.path,
        &rebase(&plan, steps(&plan, &[TodoVerb::Pick])),
        &helpers,
    )
    .unwrap_err();
    match error {
        TodoError::Busy(reason) => assert!(reason.contains("merge in progress"), "{reason}"),
        other => panic!("expected a busy repository, got {other:?}"),
    }
    assert!(!repo.has_branch("pitui-backup"));
    assert_eq!(repo.unmerged(), ["a.txt"]);
}

#[test]
fn a_branch_that_moved_since_the_plan_is_refused() {
    let repo = Repo::new();
    let commits = repo.series(&["c1", "c2"]);
    let plan = plan_of(&repo, Base::Commit(commits[0].clone())).unwrap();
    let helpers = repo.helpers();
    repo.series(&["c3"]);
    let error = run(
        &repo.path,
        &rebase(&plan, steps(&plan, &[TodoVerb::Pick])),
        &helpers,
    )
    .unwrap_err();
    match error {
        TodoError::Refused { command, stderr } => {
            assert_eq!(command, REBASE);
            assert_eq!(stderr, "main moved since the plan was made; plan again");
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert!(!repo.has_branch("pitui-backup"));
}

#[test]
fn a_helper_directory_that_is_not_there_is_refused_and_no_backup_is_left() {
    let repo = Repo::new();
    let commits = repo.series(&["c1", "c2"]);
    let plan = plan_of(&repo, Base::Commit(commits[0].clone())).unwrap();
    let nowhere = repo._temp.path().join("nowhere");
    let request = rebase(&plan, steps(&plan, &[TodoVerb::Pick]));
    let error = run(&repo.path, &request, &nowhere).unwrap_err();
    assert!(matches!(error, TodoError::Options(reason) if reason.contains("does not exist")));
    assert!(!repo.has_branch("pitui-backup"));
    assert_eq!(repo.head(), commits[1]);
    let error = run(&repo.path, &request, Path::new("helpers")).unwrap_err();
    assert!(matches!(error, TodoError::Options(reason) if reason.contains("absolute")));
    assert!(!repo.has_branch("pitui-backup"));
}

#[test]
fn a_backup_name_that_is_no_branch_name_or_is_taken_is_refused_before_git_runs() {
    let repo = Repo::new();
    let commits = repo.series(&["c1", "c2"]);
    let plan = plan_of(&repo, Base::Commit(commits[0].clone())).unwrap();
    let helpers = repo.helpers();
    repo.git(&["branch", "taken", &commits[0].0]);
    let mut request = rebase(&plan, steps(&plan, &[TodoVerb::Pick]));
    for name in ["taken", "", "  ", "bad..name", "-dash"] {
        request.backup = Some(name.to_string());
        assert!(
            matches!(
                run(&repo.path, &request, &helpers).unwrap_err(),
                TodoError::Options(_)
            ),
            "{name:?}"
        );
    }
    assert_eq!(repo.head(), commits[1]);
    // Without a backup asked for, the run goes through and makes none.
    request.backup = None;
    let report = run(&repo.path, &request, &helpers).unwrap();
    assert_eq!(report.backup, None);
    assert!(!repo.has_branch("pitui-backup"));
    assert_eq!(report.outcome, RebaseOutcome::Finished { rebuilt: 1 });
}

#[test]
fn a_rebase_of_another_branch_checks_it_out() {
    let repo = Repo::new();
    let commits = repo.series(&["c1", "c2", "c3"]);
    repo.git(&["branch", "topic", &commits[1].0]);
    let plan = plan(
        &repo.path,
        &PlanRequest {
            branch: Some("topic".to_string()),
            base: Base::Commit(commits[0].clone()),
        },
    )
    .unwrap();
    assert_eq!(plan.branch.as_deref(), Some("topic"));
    assert_eq!(subjects(&plan), ["c2"]);
    let mut request = rebase(&plan, steps(&plan, &[TodoVerb::Reword]));
    request.messages[0] = "topic renamed".to_string();
    let report = run(&repo.path, &request, &repo.helpers()).unwrap();
    assert_eq!(report.outcome, RebaseOutcome::Finished { rebuilt: 1 });
    // Git checks the branch out to rebase it.
    assert_eq!(repo.branch(), "topic");
    assert_eq!(repo.head(), report.to);
    assert_eq!(repo.subject(&report.to), "topic renamed");
    assert_eq!(repo.tip("main"), commits[2]);
    assert_eq!(repo.tip("pitui-backup"), commits[1]);
}

#[test]
fn update_refs_moves_a_dependent_with_the_commits_it_points_at() {
    let repo = Repo::new();
    let commits = repo.series(&["c1", "c2", "c3"]);
    repo.git(&["branch", "topic", &commits[2].0]);
    let plan = plan_of(&repo, Base::Commit(commits[0].clone())).unwrap();
    assert_eq!(plan.dependents, vec!["topic".to_string()]);
    let mut request = rebase(&plan, steps(&plan, &[TodoVerb::Drop, TodoVerb::Pick]));
    request.update_refs = true;
    let report = run(&repo.path, &request, &repo.helpers()).unwrap();
    assert_eq!(report.outcome, RebaseOutcome::Finished { rebuilt: 1 });
    assert_eq!(repo.tip("main"), report.to);
    // `topic` pointed at the last commit of the range, which was replayed.
    let moved = repo.tip("topic");
    assert_ne!(moved, commits[2]);
    assert_eq!(repo.subject(&moved), "c3");
    let check = checked(&repo, &request, &report.to);
    assert_eq!(check.dependents.len(), 1);
    assert_eq!(check.dependents[0].name, "topic");
    assert_eq!(check.dependents[0].from, Some(commits[2].clone()));
    assert_eq!(check.dependents[0].to, Some(moved));
    // Without the flag the dependent stays on the original commit.
    let repo = Repo::new();
    let commits = repo.series(&["c1", "c2", "c3"]);
    repo.git(&["branch", "topic", &commits[2].0]);
    let plan = plan_of(&repo, Base::Commit(commits[0].clone())).unwrap();
    let request = rebase(&plan, steps(&plan, &[TodoVerb::Drop, TodoVerb::Pick]));
    let report = run(&repo.path, &request, &repo.helpers()).unwrap();
    assert_eq!(repo.tip("topic"), commits[2]);
    let check = checked(&repo, &request, &report.to);
    assert_eq!(check.dependents[0].to, Some(commits[2].clone()));
    // With the flag, every dependent's commit has to be listed for its line.
    let repo = Repo::new();
    let commits = repo.series(&["c1", "c2", "c3"]);
    repo.git(&["branch", "topic", &commits[2].0]);
    let plan = plan_of(&repo, Base::Commit(commits[0].clone())).unwrap();
    let mut request = rebase(&plan, steps(&plan, &[TodoVerb::Pick]));
    request.update_refs = true;
    let error = run(&repo.path, &request, &repo.helpers()).unwrap_err();
    assert!(
        matches!(error, TodoError::Options(ref reason) if reason.contains("refs/heads/topic")),
        "{error}"
    );
    assert_eq!(repo.head(), commits[2]);
}

#[test]
fn a_root_rebase_replays_every_commit_and_the_first_one_keeps_no_parent() {
    let repo = Repo::new();
    let initial = repo.head();
    let commits = repo.series(&["c1", "c2"]);
    let plan = plan_of(&repo, Base::Root).unwrap();
    assert_eq!(plan.base, None);
    let mut request = rebase(
        &plan,
        steps(&plan, &[TodoVerb::Reword, TodoVerb::Pick, TodoVerb::Pick]),
    );
    request.messages[0] = "root renamed".to_string();
    let report = run(&repo.path, &request, &repo.helpers()).unwrap();
    assert_eq!(report.outcome, RebaseOutcome::Finished { rebuilt: 3 });
    assert_eq!(repo.tip("pitui-backup"), commits[1]);
    let root = CommitHash(repo.git(&["rev-list", "--max-parents=0", "HEAD"]));
    assert_eq!(repo.subject(&root), "root renamed");
    assert_ne!(root, initial);
    let check = checked(&repo, &request, &report.to);
    assert_eq!(check.groups.len(), 3);
    let first = check.groups[0].actual.as_ref().unwrap();
    assert!(first.parents.is_empty());
    assert_eq!(
        written(&check.groups[0]),
        ("root renamed".to_string(), "root renamed".to_string())
    );
    assert_eq!(
        written(&check.groups[2]),
        ("c2".to_string(), "c2".to_string())
    );
}

#[test]
fn a_rebase_onto_another_commit_replays_there_and_check_reads_after_that_commit() {
    let repo = Repo::new();
    let initial = repo.head();
    let commits = repo.series(&["c1", "c2", "c3"]);
    let plan = plan_of(&repo, Base::Commit(commits[0].clone())).unwrap();
    let mut request = rebase(&plan, steps(&plan, &[TodoVerb::Pick, TodoVerb::Pick]));
    request.onto = Some(initial.0.clone());
    let report = run(&repo.path, &request, &repo.helpers()).unwrap();
    assert_eq!(report.outcome, RebaseOutcome::Finished { rebuilt: 2 });
    assert_eq!(CommitHash(repo.git(&["rev-parse", "HEAD~2"])), initial);
    assert!(!repo.exists("c1.txt"));
    // The plan's base names the commit the range is read after: the `--onto`.
    let mut onto_plan = plan.clone();
    onto_plan.base = Some(initial.clone());
    let mut onto_request = request.clone();
    onto_request.plan = onto_plan;
    let check = checked(&repo, &onto_request, &report.to);
    assert_eq!(check.groups.len(), 2);
    assert_eq!(
        written(&check.groups[0]),
        ("c2".to_string(), "c2".to_string())
    );
    assert_eq!(
        check.groups[0].actual.as_ref().unwrap().parents,
        vec![initial]
    );
}

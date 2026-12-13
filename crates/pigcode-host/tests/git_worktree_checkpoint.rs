//! End-to-end integration tests for M1-06: native Git CLI wrapper, worktree session workspaces,
//! `.worktreeinclude` anti-symlink-escape copying, zero-pollution checkpoints, historical/live
//! diffs, and workspace-only checkpoint restoration.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use pigcode_host::git::{
    CaptureCheckpointRequest, CheckpointEngine, CreateWorktreeRequest, DiffPageRequest,
    FinalizeRunCheckpointRequest, GitCli, GitError, RemoveWorktreeRequest,
    RestoreCheckpointRequest, canonicalize_or_normalize, checkpoint_ref, create_worktree,
    diff_checkpoints, diff_working_tree, discover_external_worktrees, external_worktree_id,
    normalize_git_path, paginate_utf8_patch, remove_worktree, resolve_repo_layout,
    validate_branch_name, validate_include_candidate, validate_ref_segment,
};
#[cfg(unix)]
use pigcode_host::git::{GitExecOptions, IncludeSkipReason, list_worktrees};
use pigcode_protocol::{CheckpointPhase, ErrorCode, ProjectId, RunId, ThreadId};
use tempfile::TempDir;

/// Helper running synchronous `git` setup commands inside isolated test repos
/// without mutating global git configuration.
fn run_git(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("failed to execute git in test setup");
    assert!(
        out.status.success(),
        "git {args:?} failed in {}: stdout={} stderr={}",
        cwd.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn init_empty_repo(root: &Path) {
    fs::create_dir_all(root).expect("create repo dir");
    run_git(root, &["init", "-q"]);
    run_git(root, &["config", "user.name", "Pigcode Test"]);
    run_git(root, &["config", "user.email", "test@pigcode.local"]);
    run_git(root, &["config", "core.autocrlf", "false"]);
}

fn init_committed_repo(dir: &Path) -> (PathBuf, String) {
    let repo = dir.join("sample-project");
    init_empty_repo(&repo);
    fs::write(
        repo.join(".gitignore"),
        ".env\n.env.*\nsecrets/\nignored_only.txt\nnode_modules/\n",
    )
    .expect("write .gitignore");
    fs::create_dir_all(repo.join("packages/app")).expect("create subdir");
    fs::write(repo.join("README.md"), "# Sample\n").expect("write README");
    fs::write(repo.join("packages/app/main.rs"), "fn main() {}\n").expect("write main.rs");
    run_git(&repo, &["add", "-A"]);
    run_git(&repo, &["commit", "-q", "-m", "initial commit"]);
    let head = run_git(&repo, &["rev-parse", "HEAD"]);
    (canonicalize_or_normalize(&repo), head)
}

#[cfg(unix)]
fn create_symlink(src: &Path, dst: &Path) {
    std::os::unix::fs::symlink(src, dst).expect("create unix symlink");
}

#[tokio::test]
async fn cli_enforces_error_context_timeout_and_repo_layout() {
    let tmp = TempDir::new().expect("tempdir");
    let cli = GitCli::new();

    // 1. Non-git directory returns structured NotAGitRepository with stderr.
    let non_git = tmp.path().join("plain-dir");
    fs::create_dir_all(&non_git).expect("create plain dir");
    let err = resolve_repo_layout(&cli, &non_git)
        .await
        .expect_err("non-git dir must fail");
    assert!(matches!(err, GitError::NotAGitRepository { .. }));
    assert_eq!(err.error_code(), ErrorCode::InvalidParams);

    // 2. Command failure preserves stderr without swallowing it.
    let (repo, _head) = init_committed_repo(tmp.path());
    let cmd_err = cli
        .run(
            Some(&repo),
            ["rev-parse", "--verify", "refs/heads/does-not-exist"],
        )
        .await
        .expect_err("missing ref must fail");
    match cmd_err {
        GitError::CommandFailed { stderr, .. } => {
            assert!(!stderr.trim().is_empty(), "stderr must not be swallowed");
        }
        other => panic!("expected CommandFailed, got {other:?}"),
    }

    // 3. Layout resolves root and tracked subdirectory with `/` separators.
    let sub_layout = resolve_repo_layout(&cli, &repo.join("packages/app"))
        .await
        .expect("subdir layout");
    assert_eq!(sub_layout.repo_root, repo);
    assert_eq!(sub_layout.subdir, "packages/app");
    assert_eq!(
        sub_layout.git_dir,
        canonicalize_or_normalize(&repo.join(".git"))
    );
    assert_eq!(sub_layout.git_common_dir, sub_layout.git_dir);

    // 4. Explicit timeout kills slow child process cleanly.
    #[cfg(unix)]
    {
        let sleep_cli = GitCli::with_binary("/bin/sleep");
        let opts = GitExecOptions::new(Duration::from_millis(80));
        // Note: GitCli prepends `--no-pager ...`, so invoke a tiny shell wrapper for sleep test.
        let sleeper = tmp.path().join("slow-git.sh");
        fs::write(&sleeper, "#!/bin/sh\nsleep 5\n").expect("write sleeper");
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&sleeper, fs::Permissions::from_mode(0o755)).expect("chmod");
        let _ = sleep_cli;
        let slow_cli = GitCli::with_binary(&sleeper);
        let timeout_err = slow_cli
            .run_raw(Some(&repo), ["status"], &opts)
            .await
            .expect_err("slow git must time out");
        assert!(matches!(timeout_err, GitError::CommandTimedOut { .. }));
    }
}

#[tokio::test]
async fn worktree_create_subdir_cas_branch_validation_and_includes() {
    let tmp = TempDir::new().expect("tempdir");
    let (repo, head) = init_committed_repo(tmp.path());
    let cli = GitCli::new();

    // Branch name security checks.
    for bad in [
        "-evil",
        "--orphan",
        "HEAD",
        "feat..bad",
        "bad\0name",
        "bad\nline",
        "a.lock",
    ] {
        let err = validate_branch_name(&cli, &repo, bad)
            .await
            .expect_err("unsafe branch must be rejected");
        assert!(matches!(err, GitError::InvalidBranchName { .. }));
        assert_eq!(err.error_code(), ErrorCode::GitInvalidBranchName);
    }

    // Untracked subdirectory fails `git cat-file -t <commit>:<subdir> == tree` before creating branch.
    let untracked_sub = repo.join("untracked-sub");
    fs::create_dir_all(&untracked_sub).expect("create untracked subdir");
    let sub_err = create_worktree(
        &cli,
        &CreateWorktreeRequest {
            project_path: untracked_sub,
            branch: "feat/untracked-sub".to_owned(),
            base_ref: None,
        },
    )
    .await
    .expect_err("untracked subdir must fail");
    assert!(matches!(sub_err, GitError::InvalidSubdir { .. }));
    // Confirm branch was never created.
    let refs = run_git(&repo, &["branch", "--list", "feat/untracked-sub"]);
    assert!(refs.is_empty());

    // Prepare `.worktreeinclude` and test files for intersection + anti-symlink-escape.
    fs::write(
        repo.join(".worktreeinclude"),
        ".env\n.env.escape\nsecrets/api.key\nnot_ignored.txt\n.git/config\n",
    )
    .expect("write .worktreeinclude");
    fs::write(repo.join(".env"), "DATABASE_URL=postgres://local\n").expect("write .env");
    fs::create_dir_all(repo.join("secrets")).expect("create secrets");
    fs::write(repo.join("secrets/api.key"), "key-12345\n").expect("write api.key");
    fs::write(repo.join("ignored_only.txt"), "do-not-copy\n").expect("write ignored_only");
    fs::create_dir_all(repo.join("node_modules/pkg")).expect("create node_modules");
    fs::write(
        repo.join("node_modules/pkg/index.js"),
        "module.exports = 1;\n",
    )
    .expect("write node_modules file");
    fs::write(repo.join("not_ignored.txt"), "untracked-not-ignored\n").expect("write not_ignored");

    // Outside secret target for symlink escape test.
    let outside_secret = tmp.path().join("outside-secret.txt");
    fs::write(&outside_secret, "TOP_SECRET_OUTSIDE\n").expect("write outside secret");
    #[cfg(unix)]
    create_symlink(&outside_secret, &repo.join(".env.escape"));

    // Create worktree from tracked subdirectory `packages/app`.
    let created = create_worktree(
        &cli,
        &CreateWorktreeRequest {
            project_path: repo.join("packages/app"),
            branch: "feat/session-1".to_owned(),
            base_ref: None,
        },
    )
    .await
    .expect("create worktree");

    assert_eq!(created.branch, "feat/session-1");
    assert_eq!(created.base_commit, head);
    assert_eq!(created.subdir, "packages/app");
    assert_eq!(
        created.cwd,
        canonicalize_or_normalize(&created.path.join("packages/app"))
    );
    assert_eq!(created.path.parent(), repo.parent());
    assert!(
        created
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|n| n.starts_with("sample-project-pigcode-")),
        "sibling worktree name mismatch: {}",
        created.path.display()
    );

    // Intersection files copied accurately.
    assert_eq!(
        fs::read_to_string(created.path.join(".env")).expect("copied .env"),
        "DATABASE_URL=postgres://local\n"
    );
    assert_eq!(
        fs::read_to_string(created.path.join("secrets/api.key")).expect("copied api.key"),
        "key-12345\n"
    );
    assert!(created.includes.copied.contains(&".env".to_owned()));
    assert!(
        created
            .includes
            .copied
            .contains(&"secrets/api.key".to_owned())
    );

    // Non-intersection files were NOT copied.
    assert!(!created.path.join("ignored_only.txt").exists());
    assert!(!created.path.join("node_modules/pkg/index.js").exists());
    assert!(!created.path.join("not_ignored.txt").exists());

    // Escaping symlink was NEVER copied and was recorded as SymlinkEscape.
    #[cfg(unix)]
    {
        assert!(
            fs::symlink_metadata(created.path.join(".env.escape")).is_err(),
            "escaping symlink must never be copied into worktree"
        );
        assert!(
            created
                .includes
                .skipped
                .iter()
                .any(|s| s.path == ".env.escape" && s.reason == IncludeSkipReason::SymlinkEscape),
            "expected .env.escape recorded as SymlinkEscape, got {:?}",
            created.includes.skipped
        );
    }

    // Direct validation checks for path traversal, `.git`, source symlink dir, and dest symlink dir.
    assert!(matches!(
        validate_include_candidate(&repo, &created.path, "../outside-secret.txt"),
        Err(GitError::InvalidPath { .. })
    ));
    assert!(matches!(
        validate_include_candidate(&repo, &created.path, ".git/config"),
        Err(GitError::InvalidPath { .. })
    ));
    #[cfg(unix)]
    {
        let outside_dir = tmp.path().join("outside-dir");
        fs::create_dir_all(&outside_dir).expect("create outside dir");
        fs::write(outside_dir.join("leak.env"), "LEAK=1\n").expect("write outside leak");
        create_symlink(&outside_dir, &repo.join("src-link-dir"));
        assert!(matches!(
            validate_include_candidate(&repo, &created.path, "src-link-dir/leak.env"),
            Err(GitError::SymlinkEscape { .. })
        ));

        // Destination-side symlink escape guard.
        fs::create_dir_all(repo.join("dst-link-dir")).expect("create real source dir");
        fs::write(repo.join("dst-link-dir/target.env"), "OK=1\n").expect("write source file");
        create_symlink(&outside_dir, &created.path.join("dst-link-dir"));
        assert!(matches!(
            validate_include_candidate(&repo, &created.path, "dst-link-dir/target.env"),
            Err(GitError::SymlinkEscape { .. })
        ));
    }

    // CAS branch creation rejects duplicate branch atomically with Conflict.
    let dup_err = create_worktree(
        &cli,
        &CreateWorktreeRequest {
            project_path: repo.clone(),
            branch: "feat/session-1".to_owned(),
            base_ref: None,
        },
    )
    .await
    .expect_err("duplicate branch must fail via CAS");
    assert!(matches!(dup_err, GitError::BranchAlreadyExists { .. }));
    assert_eq!(dup_err.error_code(), ErrorCode::Conflict);
}

#[cfg(unix)]
#[tokio::test]
async fn worktree_create_rolls_back_directory_and_branch_on_failure() {
    let tmp = TempDir::new().expect("tempdir");
    let (repo, _head) = init_committed_repo(tmp.path());
    let cli = GitCli::new();

    // Plant `.worktreeinclude` as a symlink pointing outside `repo` so `copy_worktree_includes`
    // fails AFTER CAS branch creation and `git worktree add` have already succeeded.
    let outside_rules = tmp.path().join("evil-rules");
    fs::write(&outside_rules, ".env\n").expect("write outside rules");
    create_symlink(&outside_rules, &repo.join(".worktreeinclude"));

    let err = create_worktree(
        &cli,
        &CreateWorktreeRequest {
            project_path: repo.clone(),
            branch: "feat/will-rollback".to_owned(),
            base_ref: None,
        },
    )
    .await
    .expect_err("escaping .worktreeinclude symlink must fail and trigger rollback");
    assert!(matches!(err, GitError::SymlinkEscape { .. }));

    // 1. No sibling `sample-project-pigcode-*` directory left behind.
    let leftovers: Vec<_> = fs::read_dir(tmp.path())
        .expect("read tmp dir")
        .filter_map(Result::ok)
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("sample-project-pigcode-")
        })
        .collect();
    assert!(
        leftovers.is_empty(),
        "rollback must remove sibling worktree dir, found {leftovers:?}"
    );

    // 2. `git worktree list` only reports the primary checkout.
    let entries = list_worktrees(&cli, &repo).await.expect("list worktrees");
    assert_eq!(entries.len(), 1);
    assert!(entries[0].is_main);

    // 3. The newly created branch was atomically deleted by CAS rollback.
    let branch_check = run_git(&repo, &["branch", "--list", "feat/will-rollback"]);
    assert!(
        branch_check.is_empty(),
        "rollback must delete newly created branch, found: {branch_check}"
    );
}

#[tokio::test]
async fn external_worktree_discovery_and_ignored_env_removal_guard() {
    let tmp = TempDir::new().expect("tempdir");
    let (repo, _head) = init_committed_repo(tmp.path());
    let cli = GitCli::new();
    let project_id = ProjectId("proj_alpha".to_owned());

    // Create one Pigcode-managed worktree and one external user-created worktree.
    let managed = create_worktree(
        &cli,
        &CreateWorktreeRequest {
            project_path: repo.clone(),
            branch: "feat/managed".to_owned(),
            base_ref: None,
        },
    )
    .await
    .expect("create managed worktree");

    let ext_path = tmp.path().join("external-manual-wt");
    run_git(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "feat/external",
            ext_path.to_str().expect("utf8 path"),
        ],
    );
    let canon_ext = canonicalize_or_normalize(&ext_path);

    // Discover external worktrees (excluding main repo and known managed path).
    let discovered = discover_external_worktrees(
        &cli,
        &project_id,
        &repo,
        std::slice::from_ref(&managed.path),
    )
    .await
    .expect("discover external worktrees");
    assert_eq!(discovered.len(), 1);
    assert!(discovered[0].external);
    assert_eq!(discovered[0].path, canon_ext);
    assert_eq!(discovered[0].branch.as_deref(), Some("feat/external"));
    assert_eq!(
        discovered[0].id,
        external_worktree_id(&project_id, &canon_ext)
    );

    // External worktree removal is strictly forbidden.
    let ext_rm_err = remove_worktree(
        &cli,
        &RemoveWorktreeRequest {
            project_path: repo.clone(),
            worktree_path: canon_ext.clone(),
            external: true,
            force: true,
        },
    )
    .await
    .expect_err("external worktree must not be removable");
    assert!(matches!(
        ext_rm_err,
        GitError::WorktreeExternalReadOnly { .. }
    ));
    assert_eq!(ext_rm_err.error_code(), ErrorCode::Forbidden);
    assert!(canon_ext.exists());

    // Managed worktree with untracked ignored `.env` refuses non-forced removal.
    fs::write(managed.path.join(".env"), "API_KEY=do-not-lose\n").expect("write .env");
    let env_err = remove_worktree(
        &cli,
        &RemoveWorktreeRequest {
            project_path: repo.clone(),
            worktree_path: managed.path.clone(),
            external: false,
            force: false,
        },
    )
    .await
    .expect_err("worktree containing ignored .env must refuse deletion without force");
    match env_err {
        GitError::WorktreeHasIgnoredFiles { files, .. } => {
            assert!(files.contains(&".env".to_owned()), "got files={files:?}");
        }
        other => panic!("expected WorktreeHasIgnoredFiles, got {other:?}"),
    }
    assert!(
        managed.path.exists(),
        "refused worktree must remain on disk"
    );

    // Forced removal succeeds and preserves the branch & commits.
    remove_worktree(
        &cli,
        &RemoveWorktreeRequest {
            project_path: repo.clone(),
            worktree_path: managed.path.clone(),
            external: false,
            force: true,
        },
    )
    .await
    .expect("forced removal should succeed");
    assert!(!managed.path.exists());
    let preserved_branch = run_git(&repo, &["rev-parse", "--verify", "refs/heads/feat/managed"]);
    assert_eq!(preserved_branch, managed.base_commit);
}

#[tokio::test]
async fn checkpoint_capture_is_byte_for_byte_zero_pollution_on_head_and_index() {
    let tmp = TempDir::new().expect("tempdir");
    let (repo, head_sha) = init_committed_repo(tmp.path());

    // Remove local user.name/user.email to prove checkpoint capture does NOT rely on gitconfig.
    let unset_name = Command::new("git")
        .current_dir(&repo)
        .args(["config", "--unset", "user.name"])
        .output()
        .expect("run git config --unset user.name");
    assert!(unset_name.status.success());
    let unset_email = Command::new("git")
        .current_dir(&repo)
        .args(["config", "--unset", "user.email"])
        .output()
        .expect("run git config --unset user.email");
    assert!(unset_email.status.success());

    // Stage one change in user's `.git/index`, then make a different unstaged edit + untracked file + ignored `.env`.
    fs::write(repo.join("README.md"), "# Staged Version\n").expect("write staged");
    run_git(&repo, &["add", "README.md"]);
    fs::write(repo.join("README.md"), "# Working Tree Version\n").expect("write unstaged");
    fs::write(repo.join("new_note.txt"), "untracked content\n").expect("write untracked");
    fs::write(repo.join(".env"), "SECRET_TOKEN=xyz\n").expect("write ignored .env");

    // Snapshot exact raw bytes of `HEAD`, current branch ref, and `.git/index` before capture.
    let head_path = repo.join(".git/HEAD");
    let branch_name = run_git(&repo, &["symbolic-ref", "--short", "HEAD"]);
    let branch_ref_path = repo.join(".git/refs/heads").join(&branch_name);
    let index_path = repo.join(".git/index");

    let head_bytes_before = fs::read(&head_path).expect("read HEAD before");
    let branch_bytes_before = fs::read(&branch_ref_path).expect("read branch ref before");
    let index_bytes_before = fs::read(&index_path).expect("read .git/index before");

    // Validate hidden ref segment protections.
    assert!(validate_ref_segment("../escape").is_err());
    assert!(validate_ref_segment("a/b").is_err());
    assert!(validate_ref_segment("-flag").is_err());
    assert!(validate_ref_segment("seg.lock").is_err());
    assert!(checkpoint_ref("thr_1", "../bad", CheckpointPhase::Baseline).is_err());

    let engine = CheckpointEngine::default();
    let cp = engine
        .capture_checkpoint(&CaptureCheckpointRequest {
            workspace_path: repo.clone(),
            thread_id: ThreadId("thr_01".to_owned()),
            run_id: Some(RunId("run_01".to_owned())),
            phase: CheckpointPhase::Baseline,
            label: Some("before agent run".to_owned()),
            timeout: None,
        })
        .await
        .expect("capture baseline checkpoint");

    assert_eq!(
        cp.git_ref,
        "refs/pigcode/checkpoints/thr_01/run_01/baseline"
    );
    assert_eq!(
        run_git(&repo, &["rev-parse", "--verify", &cp.git_ref]),
        cp.commit_sha
    );

    // Byte-for-byte zero pollution verification!
    assert_eq!(
        fs::read(&head_path).expect("read HEAD after"),
        head_bytes_before,
        ".git/HEAD must be byte-for-byte unchanged"
    );
    assert_eq!(
        fs::read(&branch_ref_path).expect("read branch ref after"),
        branch_bytes_before,
        "user branch ref must be byte-for-byte unchanged"
    );
    assert_eq!(
        fs::read(&index_path).expect("read .git/index after"),
        index_bytes_before,
        ".git/index must be byte-for-byte unchanged"
    );
    assert_eq!(run_git(&repo, &["rev-parse", "HEAD"]), head_sha);

    // Checkpoint tree captures exact working tree state (including untracked, excluding ignored `.env`).
    assert_eq!(
        run_git(&repo, &["show", &format!("{}:README.md", cp.commit_sha)]),
        "# Working Tree Version"
    );
    assert_eq!(
        run_git(&repo, &["show", &format!("{}:new_note.txt", cp.commit_sha)]),
        "untracked content"
    );
    let env_in_cp = Command::new("git")
        .current_dir(&repo)
        .args(["cat-file", "-e", &format!("{}:.env", cp.commit_sha)])
        .output()
        .expect("check .env absence");
    assert!(
        !env_in_cp.status.success(),
        "gitignored .env must not enter checkpoint"
    );

    // User's staged content in `.git/index` is still intact!
    assert_eq!(run_git(&repo, &["show", ":README.md"]), "# Staged Version");
}

#[tokio::test]
async fn per_workspace_lock_serializes_same_root_and_tracks_shared_worktree() {
    let tmp = TempDir::new().expect("tempdir");
    let (repo, _head) = init_committed_repo(tmp.path());
    let engine = CheckpointEngine::default();

    // 1. Same workspace root lock strictly serializes concurrent holders.
    let active_in_same = Arc::new(AtomicUsize::new(0));
    let max_in_same = Arc::new(AtomicUsize::new(0));

    let e1 = engine.clone();
    let r1 = repo.clone();
    let a1 = Arc::clone(&active_in_same);
    let m1 = Arc::clone(&max_in_same);
    let t1 = tokio::spawn(async move {
        let _g = e1.lock_workspace(&r1).await;
        let cur = a1.fetch_add(1, Ordering::SeqCst) + 1;
        m1.fetch_max(cur, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(60)).await;
        a1.fetch_sub(1, Ordering::SeqCst);
    });

    let e2 = engine.clone();
    // Pass a non-canonicalized alias (`repo/.`) to verify key normalization!
    let r2 = repo.join(".");
    let a2 = Arc::clone(&active_in_same);
    let m2 = Arc::clone(&max_in_same);
    let t2 = tokio::spawn(async move {
        let _g = e2.lock_workspace(&r2).await;
        let cur = a2.fetch_add(1, Ordering::SeqCst) + 1;
        m2.fetch_max(cur, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(60)).await;
        a2.fetch_sub(1, Ordering::SeqCst);
    });

    t1.await.expect("t1");
    t2.await.expect("t2");
    assert_eq!(
        max_in_same.load(Ordering::SeqCst),
        1,
        "same workspace root must be strictly serialized"
    );

    // 1b. Distinct worktree roots proceed concurrently without blocking each other.
    let cli = GitCli::new();
    let other_wt = create_worktree(
        &cli,
        &CreateWorktreeRequest {
            project_path: repo.clone(),
            branch: "feat/parallel-wt".to_owned(),
            base_ref: None,
        },
    )
    .await
    .expect("create second worktree for parallel test");
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let ep1 = engine.clone();
    let rp1 = repo.clone();
    let b1 = Arc::clone(&barrier);
    let p1 = tokio::spawn(async move {
        let _g = ep1.lock_workspace(&rp1).await;
        b1.wait().await;
    });
    let ep2 = engine.clone();
    let rp2 = other_wt.path.clone();
    let b2 = Arc::clone(&barrier);
    let p2 = tokio::spawn(async move {
        let _g = ep2.lock_workspace(&rp2).await;
        b2.wait().await;
    });
    tokio::time::timeout(Duration::from_secs(3), async {
        p1.await.expect("p1");
        p2.await.expect("p2");
    })
    .await
    .expect("distinct worktree locks must allow concurrent execution");

    // 2. Exclusive run attributes changed_paths; overlapping runs set shared_worktree=true and skip attribution.
    let baseline = engine
        .capture_checkpoint(&CaptureCheckpointRequest {
            workspace_path: repo.clone(),
            thread_id: ThreadId("thr_excl".to_owned()),
            run_id: Some(RunId("run_excl".to_owned())),
            phase: CheckpointPhase::Baseline,
            label: None,
            timeout: None,
        })
        .await
        .expect("baseline");

    let excl_guard = engine.begin_run(&repo, "run_excl");
    fs::write(repo.join("README.md"), "# Edited Exclusively\n").expect("edit README");
    let excl_final = engine
        .finalize_run_checkpoint(
            &excl_guard,
            &FinalizeRunCheckpointRequest {
                workspace_path: repo.clone(),
                thread_id: ThreadId("thr_excl".to_owned()),
                run_id: RunId("run_excl".to_owned()),
                baseline_commit_sha: Some(baseline.commit_sha.clone()),
                label: None,
                timeout: None,
            },
        )
        .await
        .expect("finalize exclusive");
    drop(excl_guard);

    assert!(!excl_final.shared_worktree);
    assert_eq!(excl_final.changed_paths, Some(vec!["README.md".to_owned()]));

    // Overlapping runs on same workspace.
    let g_a = engine.begin_run(&repo, "run_a");
    let g_b = engine.begin_run(&repo.join("."), "run_b");
    assert!(g_a.is_shared_worktree());
    assert!(g_b.is_shared_worktree());
    drop(g_b);
    assert!(g_a.is_shared_worktree());

    fs::write(repo.join("README.md"), "# Edited While Shared\n").expect("edit shared");
    let shared_final = engine
        .finalize_run_checkpoint(
            &g_a,
            &FinalizeRunCheckpointRequest {
                workspace_path: repo.clone(),
                thread_id: ThreadId("thr_shared".to_owned()),
                run_id: RunId("run_a".to_owned()),
                baseline_commit_sha: Some(excl_final.checkpoint.commit_sha.clone()),
                label: None,
                timeout: None,
            },
        )
        .await
        .expect("finalize shared");
    assert!(shared_final.shared_worktree);
    assert_eq!(
        shared_final.changed_paths, None,
        "shared_worktree must skip single-run changed_paths attribution"
    );
}

#[tokio::test]
async fn historical_checkpoint_diff_survives_worktree_deletion_with_utf8_pagination() {
    let tmp = TempDir::new().expect("tempdir");
    let (repo, _head) = init_committed_repo(tmp.path());
    let cli = GitCli::new();
    let engine = CheckpointEngine::new(cli.clone());

    // Create a worktree, capture baseline, make multi-byte UTF-8 edits, capture final.
    let wt = create_worktree(
        &cli,
        &CreateWorktreeRequest {
            project_path: repo.join("packages/app"),
            branch: "feat/diff-history".to_owned(),
            base_ref: None,
        },
    )
    .await
    .expect("create worktree");

    let cp_base = engine
        .capture_checkpoint(&CaptureCheckpointRequest {
            workspace_path: wt.cwd.clone(),
            thread_id: ThreadId("thr_hist".to_owned()),
            run_id: Some(RunId("run_hist".to_owned())),
            phase: CheckpointPhase::Baseline,
            label: None,
            timeout: None,
        })
        .await
        .expect("baseline cp");

    fs::write(
        wt.path.join("packages/app/main.rs"),
        "fn main() {\n    println!(\"你好，检查点世界 🚀🦀\");\n    println!(\"第二行多字节内容\");\n}\n",
    )
    .expect("edit main.rs");
    fs::write(wt.path.join("ROOT_ONLY.txt"), "outside subdir\n").expect("write root file");

    let cp_final = engine
        .capture_checkpoint(&CaptureCheckpointRequest {
            workspace_path: wt.cwd.clone(),
            thread_id: ThreadId("thr_hist".to_owned()),
            run_id: Some(RunId("run_hist".to_owned())),
            phase: CheckpointPhase::Final,
            label: None,
            timeout: None,
        })
        .await
        .expect("final cp");

    // Delete the worktree completely!
    remove_worktree(
        &cli,
        &RemoveWorktreeRequest {
            project_path: repo.clone(),
            worktree_path: wt.path.clone(),
            external: false,
            force: true,
        },
    )
    .await
    .expect("delete worktree");
    assert!(
        !wt.path.exists(),
        "worktree must be deleted before reading historical diff"
    );

    // 1. Full repo historical diff via `--git-dir <git_common_dir>` still works!
    let full = diff_checkpoints(
        &cli,
        &cp_base.git_common_dir,
        &cp_base.git_ref,
        &cp_final.git_ref,
        None,
        &DiffPageRequest::default(),
    )
    .await
    .expect("historical diff after worktree deletion must succeed");
    assert_eq!(
        full.changed_paths,
        vec![
            "ROOT_ONLY.txt".to_owned(),
            "packages/app/main.rs".to_owned()
        ]
    );
    assert!(full.patch.contains("你好，检查点世界 🚀🦀"));
    assert!(!full.has_more);

    // 2. `--relative=packages/app` scopes diff to project subdirectory and strips prefix!
    let scoped = diff_checkpoints(
        &cli,
        &cp_base.git_common_dir,
        &cp_base.commit_sha,
        &cp_final.commit_sha,
        Some("packages/app"),
        &DiffPageRequest::default(),
    )
    .await
    .expect("scoped historical diff");
    assert_eq!(scoped.changed_paths, vec!["main.rs".to_owned()]);
    assert!(!scoped.patch.contains("ROOT_ONLY.txt"));

    // 3. Clean UTF-8 byte & line pagination reproduces the full patch identically without breaking UTF-8.
    let mut reassembled = String::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let page = diff_checkpoints(
            &cli,
            &cp_base.git_common_dir,
            &cp_base.git_ref,
            &cp_final.git_ref,
            None,
            &DiffPageRequest {
                cursor: cursor.clone(),
                limit_bytes: Some(37),
                max_lines: Some(3),
            },
        )
        .await
        .expect("paginated historical diff");
        reassembled.push_str(&page.patch);
        pages += 1;
        if !page.has_more {
            assert!(page.next_cursor.is_none());
            break;
        }
        cursor = page.next_cursor;
        assert!(pages < 100, "pagination loop safety bound");
    }
    assert_eq!(reassembled, full.patch);
    assert!(pages > 2);

    // Verify invalid mid-character UTF-8 cursor is rejected cleanly.
    let bad_cursor = paginate_utf8_patch(
        "你好世界",
        &DiffPageRequest {
            cursor: Some("1".to_owned()),
            limit_bytes: Some(8),
            max_lines: None,
        },
    );
    assert!(matches!(bad_cursor, Err(GitError::InvalidCursor { .. })));
}

#[tokio::test]
async fn workbench_preview_matches_full_first_page_at_utf8_and_file_boundaries() {
    use pigcode_host::git::diff::preview_working_tree;

    let tmp = TempDir::new().unwrap();
    let (repo, _) = init_committed_repo(tmp.path());
    let cli = GitCli::new();
    fs::write(repo.join("staged.txt"), "首行\n🚀中文正文\n").unwrap();
    run_git(&repo, &["add", "staged.txt"]);
    fs::write(repo.join("a.txt"), "第二行\n尾行\n").unwrap();
    fs::write(repo.join("b.txt"), "第三行\n").unwrap();
    let full = diff_working_tree(&cli, &repo, None, &DiffPageRequest::default())
        .await
        .unwrap();
    assert!(!full.has_more);
    assert_eq!(full.total_bytes, full.patch.len());
    assert_eq!(full.changed_paths.len(), 3);
    for limit in [
        full.patch.find('🚀').unwrap() + 1,
        full.patch.find("diff --git a/a.txt").unwrap(),
        full.patch.find("尾行").unwrap() + 2,
        full.total_bytes - 1,
        full.total_bytes,
        full.total_bytes + 1,
    ] {
        let expected = paginate_utf8_patch(
            &full.patch,
            &DiffPageRequest {
                limit_bytes: Some(limit),
                ..Default::default()
            },
        )
        .unwrap();
        let preview = preview_working_tree(&cli, &repo, limit).await.unwrap();
        assert_eq!(preview.patch, expected.patch, "limit {limit}");
        assert_eq!(preview.truncated, expected.has_more);
        assert_eq!(preview.total_files, full.changed_paths.len());
        assert!(!preview.patch.contains('�'));
    }

    // More than a pipe buffer of tracked output: drain without retaining it.
    fs::write(repo.join("staged.txt"), "长行文本\n".repeat(100_000)).unwrap();
    let preview = tokio::time::timeout(
        Duration::from_secs(10),
        preview_working_tree(&cli, &repo, 4096),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(preview.truncated && preview.patch.len() <= 4096);
    assert_eq!(preview.total_files, 3);
    assert!(preview.patch.ends_with('\n'));
}

#[tokio::test]
async fn live_diff_supports_empty_unborn_repo_via_empty_tree_and_untracked_files() {
    let tmp = TempDir::new().expect("tempdir");
    let empty_repo = tmp.path().join("brand-new-empty");
    init_empty_repo(&empty_repo);

    // Create `.gitignore`, a staged file, an untracked file, and an ignored `.env` — ZERO commits!
    fs::write(empty_repo.join(".gitignore"), ".env\n").expect("write .gitignore");
    fs::write(empty_repo.join("staged.txt"), "hello staged\n").expect("write staged");
    run_git(&empty_repo, &["add", "staged.txt"]);
    fs::write(empty_repo.join("untracked.txt"), "你好未跟踪\nline 2\n").expect("write untracked");
    fs::write(empty_repo.join(".env"), "IGNORED_SECRET=1\n").expect("write .env");

    let cli = GitCli::new();
    let live = diff_working_tree(&cli, &empty_repo, None, &DiffPageRequest::default())
        .await
        .expect("live diff on empty repo must succeed via EMPTY_TREE");

    assert_eq!(
        live.changed_paths,
        vec![
            ".gitignore".to_owned(),
            "staged.txt".to_owned(),
            "untracked.txt".to_owned()
        ]
    );
    assert!(live.patch.contains("+hello staged"));
    assert!(live.patch.contains("+你好未跟踪"));
    assert!(!live.patch.contains("IGNORED_SECRET"));
    assert!(!live.untracked_truncated);

    // Verify protocol conversion helper preserves fields cleanly.
    let proto = live.clone().into_protocol_result();
    assert_eq!(proto.patch, live.patch);
    assert_eq!(proto.changed_paths, live.changed_paths);
    assert_eq!(proto.has_more, live.has_more);
}

#[tokio::test]
async fn restore_restores_tracked_and_untracked_files_without_rewriting_head_or_removing_git() {
    let tmp = TempDir::new().expect("tempdir");
    let (repo, _initial_head) = init_committed_repo(tmp.path());
    let cli = GitCli::new();
    let engine = CheckpointEngine::new(cli.clone());

    // Test restore inside a linked worktree (where `.git` is a file!) to verify `.git` preservation too.
    let wt = create_worktree(
        &cli,
        &CreateWorktreeRequest {
            project_path: repo.clone(),
            branch: "feat/restore-test".to_owned(),
            base_ref: None,
        },
    )
    .await
    .expect("create worktree");

    // Pre-checkpoint workspace state: tracked README, pre-existing untracked note, ignored `.env`.
    fs::write(wt.path.join("pre_untracked.txt"), "keep-me-from-baseline\n")
        .expect("write pre_untracked");
    fs::write(wt.path.join(".env"), "LOCAL_ENV=preserved\n").expect("write .env");

    let baseline = engine
        .capture_checkpoint(&CaptureCheckpointRequest {
            workspace_path: wt.path.clone(),
            thread_id: ThreadId("thr_restore".to_owned()),
            run_id: Some(RunId("run_restore".to_owned())),
            phase: CheckpointPhase::Baseline,
            label: None,
            timeout: None,
        })
        .await
        .expect("capture baseline");

    // Simulate user/agent making commits (advancing HEAD!), editing tracked files, deleting pre_untracked,
    // and creating new untracked files & nested directories.
    fs::write(wt.path.join("README.md"), "# Committed After Baseline\n").expect("edit README");
    fs::write(wt.path.join("added_committed.txt"), "committed after\n").expect("add file");
    run_git(&wt.path, &["add", "README.md", "added_committed.txt"]);
    run_git(
        &wt.path,
        &["commit", "-q", "-m", "post-baseline user commit"],
    );
    let head_before_restore = run_git(&wt.path, &["rev-parse", "HEAD"]);
    let branch_before_restore = run_git(&wt.path, &["rev-parse", "refs/heads/feat/restore-test"]);
    assert_eq!(head_before_restore, branch_before_restore);

    fs::write(wt.path.join("README.md"), "# Unstaged Dirty Edit\n").expect("dirty README");
    fs::remove_file(wt.path.join("pre_untracked.txt")).expect("delete pre_untracked");
    fs::write(wt.path.join("added_untracked.txt"), "junk\n").expect("write added_untracked");
    fs::create_dir_all(wt.path.join("nested_junk/deep")).expect("create nested_junk");
    fs::write(wt.path.join("nested_junk/deep/file.txt"), "junk2\n").expect("write nested junk");

    let git_file_before = fs::read(wt.path.join(".git")).expect("read worktree .git pointer");

    let restored = engine
        .restore_checkpoint(&RestoreCheckpointRequest {
            workspace_path: wt.path.clone(),
            source_rev: baseline.git_ref.clone(),
            timeout: None,
        })
        .await
        .expect("restore baseline checkpoint");

    assert_eq!(restored.restored_commit_sha, baseline.commit_sha);
    assert_eq!(restored.workspace_root, wt.path);

    // 1. Tracked and pre-existing untracked files are accurately restored to baseline.
    assert_eq!(
        fs::read_to_string(wt.path.join("README.md")).expect("README restored"),
        "# Sample\n"
    );
    assert_eq!(
        fs::read_to_string(wt.path.join("pre_untracked.txt")).expect("pre_untracked restored"),
        "keep-me-from-baseline\n"
    );

    // 2. Files added after baseline (both committed and untracked) are removed from workspace.
    assert!(!wt.path.join("added_committed.txt").exists());
    assert!(!wt.path.join("added_untracked.txt").exists());
    assert!(!wt.path.join("nested_junk").exists());

    // 3. `.git` and gitignored `.env` are untouched.
    assert_eq!(
        fs::read(wt.path.join(".git")).expect("worktree .git preserved"),
        git_file_before
    );
    assert_eq!(
        fs::read_to_string(wt.path.join(".env")).expect(".env preserved"),
        "LOCAL_ENV=preserved\n"
    );

    // 4. Branch history and `HEAD` were NEVER rewritten!
    assert_eq!(
        run_git(&wt.path, &["rev-parse", "HEAD"]),
        head_before_restore
    );
    assert_eq!(
        run_git(&wt.path, &["rev-parse", "refs/heads/feat/restore-test"]),
        branch_before_restore
    );
    assert!(
        !normalize_git_path(&wt.path).contains('\\'),
        "normalized path must only use forward slashes"
    );
}

#[tokio::test]
async fn restore_empty_checkpoint_on_empty_repo_cleans_untracked_without_failing() {
    let tmp = TempDir::new().expect("tempdir");
    let empty_repo = tmp.path().join("empty-restore");
    init_empty_repo(&empty_repo);
    let engine = CheckpointEngine::default();

    let empty_cp = engine
        .capture_checkpoint(&CaptureCheckpointRequest {
            workspace_path: empty_repo.clone(),
            thread_id: ThreadId("thr_empty".to_owned()),
            run_id: None,
            phase: CheckpointPhase::Manual,
            label: Some("initial empty snapshot".to_owned()),
            timeout: None,
        })
        .await
        .expect("capture empty manual checkpoint");

    fs::write(empty_repo.join("temp_untracked.txt"), "remove me\n").expect("write untracked");
    engine
        .restore_checkpoint(&RestoreCheckpointRequest {
            workspace_path: empty_repo.clone(),
            source_rev: empty_cp.commit_sha.clone(),
            timeout: None,
        })
        .await
        .expect("restore empty checkpoint on empty repo must succeed");

    assert!(!empty_repo.join("temp_untracked.txt").exists());
    assert!(empty_repo.join(".git").is_dir());
}

#[tokio::test]
async fn live_diff_against_checkpoint_avoids_duplicate_untracked_and_caps_200_files() {
    let tmp = TempDir::new().expect("tempdir");
    let (repo, _head) = init_committed_repo(tmp.path());
    let cli = GitCli::new();
    let engine = CheckpointEngine::new(cli.clone());

    // Capture a checkpoint containing an untracked file `note.txt`.
    fs::write(repo.join("note.txt"), "baseline untracked\n").expect("write note");
    let cp = engine
        .capture_checkpoint(&CaptureCheckpointRequest {
            workspace_path: repo.clone(),
            thread_id: ThreadId("thr_live".to_owned()),
            run_id: Some(RunId("run_live".to_owned())),
            phase: CheckpointPhase::Baseline,
            label: None,
            timeout: None,
        })
        .await
        .expect("capture cp");

    // 1. With no further changes, live diff against `cp` must be completely empty (even though `note.txt` is still untracked in `.git/index`!).
    let unchanged = diff_working_tree(&cli, &repo, Some(&cp.git_ref), &DiffPageRequest::default())
        .await
        .expect("unchanged live diff vs cp");
    assert!(
        unchanged.changed_paths.is_empty(),
        "unchanged untracked file already in checkpoint must not appear: {:?}",
        unchanged.changed_paths
    );
    assert!(unchanged.patch.is_empty());

    // 2. Modifying `note.txt` produces exactly one diff hunk against `cp` (never duplicated with `/dev/null`).
    fs::write(repo.join("note.txt"), "updated untracked\n").expect("edit note");
    let modified = diff_working_tree(&cli, &repo, Some(&cp.git_ref), &DiffPageRequest::default())
        .await
        .expect("modified live diff vs cp");
    assert_eq!(modified.changed_paths, vec!["note.txt".to_owned()]);
    assert_eq!(
        modified.patch.matches("diff --git ").count(),
        1,
        "must not duplicate diff header for checkpointed untracked file: {}",
        modified.patch
    );
    assert!(modified.patch.contains("-baseline untracked"));
    assert!(modified.patch.contains("+updated untracked"));

    // 3. Untracked file cap (MAX_UNTRACKED_DIFF_FILES = 200) sets `untracked_truncated = true`.
    let many_dir = repo.join("many");
    fs::create_dir_all(&many_dir).expect("create many dir");
    for idx in 0..205 {
        fs::write(many_dir.join(format!("f_{idx:03}.txt")), "x\n").expect("write untracked file");
    }
    let capped = diff_working_tree(&cli, &repo, Some(&cp.git_ref), &DiffPageRequest::default())
        .await
        .expect("capped live diff");
    assert!(capped.untracked_truncated);
    // 1 modified (`note.txt`) + 200 capped untracked files = 201 changed paths.
    assert_eq!(capped.changed_paths.len(), 201);
    let preview = pigcode_host::git::diff::preview_working_tree(&cli, &repo, 1024)
        .await
        .unwrap();
    assert!(preview.truncated);
    // Against HEAD the new note and all 205 new files count, even beyond the cap.
    assert_eq!(preview.total_files, 206);
}

#[tokio::test]
async fn diff_handles_branch_named_files_and_rejects_range_revisions() {
    let tmp = TempDir::new().expect("tempdir");
    let (repo, _head) = init_committed_repo(tmp.path());
    let cli = GitCli::new();
    let engine = CheckpointEngine::new(cli.clone());

    // Create a branch named `src` (colliding both with a file in `repo` AND with `src/` in cargo test CWD!).
    run_git(&repo, &["checkout", "-q", "-b", "src"]);
    fs::write(repo.join("src"), "file sharing name with branch\n")
        .expect("write branch-named file");
    run_git(&repo, &["add", "src"]);
    run_git(&repo, &["commit", "-q", "-m", "add file named src"]);

    // Modify the branch-named file in the working tree.
    fs::write(repo.join("src"), "updated branch-named file\n").expect("edit branch-named file");

    // 1. `diff_working_tree` with `base_rev = Some("src")` must NOT fail with ambiguous argument.
    let live = diff_working_tree(&cli, &repo, Some("src"), &DiffPageRequest::default())
        .await
        .expect("live diff with branch-named file must succeed");
    assert_eq!(live.changed_paths, vec!["src".to_owned()]);
    assert!(live.patch.contains("-file sharing name with branch"));
    assert!(live.patch.contains("+updated branch-named file"));

    // 2. `diff_checkpoints` (`--git-dir`, `cwd = None`) with `from_rev = "src"` must NOT fail
    //    even though `src/` exists in the test process CWD!
    let cp = engine
        .capture_checkpoint(&CaptureCheckpointRequest {
            workspace_path: repo.clone(),
            thread_id: ThreadId("thr_ambig".to_owned()),
            run_id: Some(RunId("run_ambig".to_owned())),
            phase: CheckpointPhase::Final,
            label: None,
            timeout: None,
        })
        .await
        .expect("capture checkpoint");

    let hist = diff_checkpoints(
        &cli,
        &cp.git_common_dir,
        "src",
        &cp.git_ref,
        None,
        &DiffPageRequest::default(),
    )
    .await
    .expect("historical diff with CWD-colliding branch name must succeed");
    assert_eq!(hist.changed_paths, vec!["src".to_owned()]);
    assert!(hist.patch.contains("+updated branch-named file"));

    // 3. Revision range syntax (`..` / `...`) is strictly rejected as InvalidRevision.
    for range_rev in ["HEAD~1..HEAD", "src...HEAD", ".."] {
        assert!(matches!(
            diff_working_tree(&cli, &repo, Some(range_rev), &DiffPageRequest::default()).await,
            Err(GitError::InvalidRevision { .. })
        ));
        assert!(matches!(
            diff_checkpoints(
                &cli,
                &cp.git_common_dir,
                range_rev,
                &cp.git_ref,
                None,
                &DiffPageRequest::default()
            )
            .await,
            Err(GitError::InvalidRevision { .. })
        ));
        assert!(matches!(
            engine
                .restore_checkpoint(&RestoreCheckpointRequest {
                    workspace_path: repo.clone(),
                    source_rev: range_rev.to_owned(),
                    timeout: None,
                })
                .await,
            Err(GitError::InvalidRevision { .. })
        ));
    }
}

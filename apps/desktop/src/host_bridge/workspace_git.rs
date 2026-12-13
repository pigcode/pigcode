//! Branch-only operations for the desktop project toolbar.

use std::path::Path;
use std::time::Duration;

use pigcode_host::git::{GitCli, GitExecOptions, validate_branch_name_lexical};

/// A startup probe needs the current branch, not the entire branch list.
/// Use the Host's async Git runner so a timeout also terminates the process.
pub(super) async fn inspect_head(root: &Path) -> (bool, Option<String>) {
    let git = GitCli::new();
    let options = GitExecOptions::new(Duration::from_secs(3)).read_only();
    let Ok(output) = git
        .run_raw(
            Some(root),
            ["rev-parse", "--is-inside-work-tree", "--abbrev-ref", "HEAD"],
            &options,
        )
        .await
    else {
        return (false, None);
    };
    let text = output.stdout_string();
    let mut lines = text.lines();
    if lines.next() != Some("true") {
        return (false, None);
    }
    let branch = match lines.next() {
        Some("HEAD") if output.success() => {
            let sha = git
                .run_checked(Some(root), ["rev-parse", "--short=7", "HEAD"], &options)
                .await;
            Some(sha.map_or_else(
                |_| "游离 HEAD".into(),
                |o| format!("游离 HEAD · {}", o.stdout_trimmed()),
            ))
        }
        Some(value) if output.success() && !value.is_empty() => Some(value.to_owned()),
        _ => git
            .run_checked(
                Some(root),
                ["symbolic-ref", "--quiet", "--short", "HEAD"],
                &options,
            )
            .await
            .ok()
            .map(|o| o.stdout_trimmed())
            .filter(|branch| !branch.is_empty()),
    };
    (true, branch)
}

pub(super) async fn local_branches(dir: &Path, current: Option<&str>) -> Vec<String> {
    let opts = GitExecOptions::new(Duration::from_secs(5)).read_only();
    let Ok(out) = GitCli::new()
        .run_checked(
            Some(dir),
            ["for-each-ref", "--format=%(refname:strip=2)", "refs/heads/"],
            &opts,
        )
        .await
    else {
        return Vec::new();
    };
    let mut names: Vec<_> = out
        .stdout_string()
        .lines()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    if let Some(selected) = current
        && let Some(idx) = names.iter().position(|name| name == selected)
    {
        names[..=idx].rotate_right(1);
    }
    names
}

/// A stale branch name can also be a tracked filename. Never let Git infer
/// a path checkout, which would discard the user's working-tree edits.
pub(super) async fn switch_branch(dir: &Path, branch: &str, create: bool) -> Result<(), String> {
    let name = branch.trim();
    validate_branch_name_lexical(name).map_err(|_| "请输入有效的 Git 分支名".to_owned())?;
    let args = if create {
        ["switch", "--create", name]
    } else {
        ["switch", "--no-guess", name]
    };
    let out = GitCli::new()
        .run_raw(
            Some(dir),
            args,
            &GitExecOptions::new(Duration::from_secs(30)),
        )
        .await
        .map_err(|e| format!("无法切换 Git 分支：{e}"))?;
    if !out.success() {
        let details = out.stderr_string();
        return Err(if details.trim().is_empty() {
            format!("无法切换到分支「{name}」")
        } else {
            format!("切换分支失败：{}", details.trim())
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn initial_head_probe_handles_plain_unborn_checked_out_and_detached_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        assert_eq!(inspect_head(root).await, (false, None));
        let cli = GitCli::new();
        cli.run(Some(root), ["init", "-b", "trunk"]).await.unwrap();
        assert_eq!(inspect_head(root).await, (true, Some("trunk".into())));
        cli.run(
            Some(root),
            [
                "-c",
                "user.email=qa@example.com",
                "-c",
                "user.name=QA",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-m",
                "one",
            ],
        )
        .await
        .unwrap();
        assert_eq!(inspect_head(root).await, (true, Some("trunk".into())));
        cli.run(Some(root), ["checkout", "--detach", "HEAD"])
            .await
            .unwrap();
        assert!(
            inspect_head(root)
                .await
                .1
                .unwrap()
                .starts_with("游离 HEAD · ")
        );
    }

    #[tokio::test]
    async fn a_deleted_branch_named_like_a_file_cannot_discard_unsaved_edits() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let git = GitCli::new();
        git.run(Some(dir), ["init", "-b", "trunk"]).await.unwrap();
        let file = dir.join("feature");
        std::fs::write(&file, "original").unwrap();
        git.run(Some(dir), ["add", "feature"]).await.unwrap();
        git.run(
            Some(dir),
            [
                "-c",
                "user.name=QA",
                "-c",
                "user.email=qa@example.com",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-m",
                "one",
            ],
        )
        .await
        .unwrap();
        switch_branch(dir, "feature", true).await.unwrap();
        assert_eq!(
            local_branches(dir, Some("feature")).await,
            ["feature", "trunk"]
        );
        switch_branch(dir, "trunk", false).await.unwrap();
        git.run(Some(dir), ["branch", "-d", "feature"])
            .await
            .unwrap();
        std::fs::write(&file, "unsaved").unwrap();
        assert!(switch_branch(dir, "feature", false).await.is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "unsaved");
        assert_eq!(inspect_head(dir).await.1.as_deref(), Some("trunk"));
    }
}

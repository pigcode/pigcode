//! Fetch complete, consistently paged snapshots for local and remote hosts.
//! A partial page must never replace a user's offline cache.

use std::collections::HashSet;
use std::time::Duration;

use futures_util::{StreamExt, stream};
use pigcode_host::git::{GitCli, GitExecOptions};
use pigcode_protocol::methods::ProjectListParams;

use super::*;

async fn collect_pages<T, F, Fut>(mut fetch: F, id: impl Fn(&T) -> &str) -> Result<Vec<T>, String>
where
    F: FnMut(Option<String>) -> Fut,
    Fut: std::future::Future<Output = Result<(Vec<T>, Option<String>), String>>,
{
    let mut cursor = None;
    let mut visited = HashSet::new();
    let mut ids = HashSet::new();
    let mut rows = Vec::new();
    loop {
        let (page, next) = fetch(cursor).await?;
        let next = next.filter(|value| !value.is_empty());
        if next.is_some() && page.is_empty() {
            return Err("主机返回了空的中间页，请刷新重试".into());
        }
        // A thread can move between pages when pinned or updated during a scan.
        rows.extend(
            page.into_iter()
                .filter(|row| ids.insert(id(row).to_owned())),
        );
        let Some(next) = next else { return Ok(rows) };
        if !visited.insert(next.clone()) {
            return Err("主机重复返回同一分页位置，请刷新重试".into());
        }
        cursor = Some(next);
    }
}

async fn load_projects(target: &RpcTarget) -> Result<Vec<ProjectSummary>, String> {
    collect_pages(
        |cursor| async move {
            let page: ProjectListResult = target
                .call_typed(
                    shared::PROJECT_LIST,
                    Some(&ProjectListParams {
                        cursor,
                        limit: Some(200),
                    }),
                )
                .await?;
            Ok((page.projects, page.next_cursor))
        },
        |p: &ProjectSummary| &p.id.0,
    )
    .await
}

async fn load_threads(target: &RpcTarget) -> Result<Vec<ThreadSummary>, String> {
    collect_pages(
        |cursor| async move {
            let page: ThreadListResult = target
                .call_typed(
                    shared::THREAD_LIST,
                    Some(&ThreadListParams {
                        project_id: None,
                        include_archived: Some(true),
                        cursor,
                        limit: Some(200),
                    }),
                )
                .await?;
            Ok((page.threads, page.next_cursor))
        },
        |t: &ThreadSummary| &t.id.0,
    )
    .await
}

async fn load_project(
    target: &RpcTarget,
    project: &ProjectSummary,
    is_local: bool,
) -> (ProjectId, Vec<WorktreeSummary>, (bool, Option<String>)) {
    let params = WorktreeListParams {
        project_id: project.id.clone(),
    };
    let (trees, git) = tokio::join!(
        target.call_typed::<_, WorktreeListResult>(desktop_only::WORKTREE_LIST, Some(&params)),
        async {
            if is_local && let Some(path) = &project.root_path {
                return inspect_head(Path::new(path)).await;
            }
            (false, None)
        }
    );
    (
        project.id.clone(),
        trees.map(|r| r.worktrees).unwrap_or_default(),
        git,
    )
}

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

pub(super) async fn hydrate_host(
    target: RpcTarget,
    host_id: &HostId,
) -> Result<HostHydrationPayload, String> {
    let channel = match &target {
        RpcTarget::Local(_) => HostChannel::LocalKernel,
        RpcTarget::Remote(session) => match session.welcome().channel {
            TransportChannel::Lan => HostChannel::LanDirect,
            TransportChannel::Relay => HostChannel::Relay,
        },
    };
    let is_local = matches!(target, RpcTarget::Local(_));
    let started_at = std::time::Instant::now();
    let (
        status_res,
        projects_res,
        threads_res,
        draft_res,
        agent_defaults_res,
        relay_view_res,
        pairing_view_res,
        devices_res,
        bots_res,
        bot_items_res,
        bot_channels_res,
        bot_pairings_res,
    ) = tokio::join!(
        target.call_typed::<Value, HostStatusResult>(shared::HOST_STATUS, None),
        load_projects(&target),
        load_threads(&target),
        target.call_typed::<Value, ThreadDraftOptionsResult>(shared::THREAD_DRAFT_OPTIONS, None),
        target.call_typed::<Value, AgentDefaultsGetResult>(desktop_only::AGENT_DEFAULTS_GET, None),
        target.call_typed::<Value, RelayViewResult>(desktop_only::RELAY_VIEW, None),
        target.call_typed::<Value, PairingViewResult>(desktop_only::PAIRING_VIEW, None),
        target.call_typed::<Value, DevicesListResult>(desktop_only::DEVICES_LIST, None),
        target.call_typed::<_, BotListResult>(
            shared::BOT_LIST,
            Some(&BotListParams {
                include_archived: false,
            }),
        ),
        target.call_typed::<_, pigcode_protocol::BotItemListResult>(
            shared::BOT_ITEM_LIST,
            Some(&BotItemListParams {
                bot_id: None,
                only_needs_you: false,
                include_closed: true,
            }),
        ),
        target.call_typed::<_, pigcode_protocol::BotChannelListResult>(
            shared::BOT_CHANNEL_LIST,
            Some(&BotChannelListParams {}),
        ),
        target.call_typed::<_, BotConnectorPairingListResult>(
            shared::BOT_CONNECTOR_PAIRING_LIST,
            Some(&BotConnectorPairingListParams {
                bot_id: None,
                connector_id: None,
                only_pending: true,
            }),
        ),
    );

    let status = status_res.map_err(|e| format!("stage {}: {e}", shared::HOST_STATUS))?;
    let projects = projects_res.map_err(|e| format!("stage {}: {e}", shared::PROJECT_LIST))?;
    let threads = threads_res.map_err(|e| format!("stage {}: {e}", shared::THREAD_LIST))?;
    let draft = draft_res.unwrap_or(ThreadDraftOptionsResult {
        instances: Vec::new(),
        default_instance_id: None,
        default_model_id: None,
        fallback_notice: None,
    });
    let agent_defaults = agent_defaults_res.map(|r| r.defaults).unwrap_or_default();
    let relay_view = relay_view_res.ok();
    let pairing_view = pairing_view_res.ok();
    let devices = devices_res.map(|d| d.devices).unwrap_or_default();
    let bots = bots_res.ok();
    let bot_items = bot_items_res.map(|r| r.items).ok();
    let bot_channels = bot_channels_res.map(|r| r.channels).ok();
    let bot_pairings = bot_pairings_res.map(|r| r.requests).ok();
    let rpc_elapsed = started_at.elapsed();
    if rpc_elapsed >= std::time::Duration::from_secs(2) {
        warn!(
            elapsed_ms = rpc_elapsed.as_millis() as u64,
            agent_count = draft.instances.len(),
            project_count = projects.len(),
            is_local,
            "host hydration RPC batch completed slowly"
        );
    }

    let host_status = HostM3Status::from_status_result(&status);
    let summary = HostSummary {
        id: host_id.clone(),
        name: status.host_name.clone(),
        is_local,
        protocol_version: status.protocol_version,
    };
    let slot = HostSlot {
        summary,
        online: true,
        channel,
        runtime: status.runtime,
        active_runs: status.active_runs,
        pending_requests: status.pending_requests,
        agents: draft.instances.clone(),
        default_instance_id: draft.default_instance_id.clone(),
        relay_view: relay_view.clone(),
        pairing_view: pairing_view.clone(),
        devices: devices.clone(),
        last_error: None,
    };

    let mut worktrees = HashMap::new();
    let mut project_git_info = HashMap::new();
    let mut lookups = stream::iter(0..projects.len())
        .map(|idx| load_project(&target, &projects[idx], is_local))
        .buffer_unordered(4);
    while let Some((id, trees, git)) = lookups.next().await {
        if is_local || !trees.is_empty() {
            project_git_info.insert(id.clone(), (git.0 || !trees.is_empty(), git.1));
        }
        worktrees.insert(id, trees);
    }
    drop(lookups);

    Ok(HostHydrationPayload {
        slot,
        projects,
        threads,
        worktrees,
        project_git_info,
        agents: draft.instances,
        default_instance_id: draft.default_instance_id,
        default_model_id: draft.default_model_id,
        fallback_notice: draft.fallback_notice,
        agent_defaults,
        relay_view,
        pairing_view,
        devices,
        host_status,
        bots,
        bot_items,
        bot_channels,
        bot_pairings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn loads_all_pages_in_order_and_merges_overlapping_results() {
        let items = collect_pages(
            |cursor| async move {
                let start = cursor.map_or(0, |n| n.parse::<usize>().unwrap());
                let page = (start..start + 101).map(|i| format!("p{i}")).collect();
                Ok((page, (start < 1200).then(|| (start + 100).to_string())))
            },
            String::as_str,
        )
        .await
        .unwrap();
        assert_eq!(items.len(), 1301);
        assert_eq!(items[100], "p100");
        assert_eq!(items[1300], "p1300");
    }

    #[tokio::test]
    async fn broken_cursor_chains_and_page_errors_never_publish_a_partial_snapshot() {
        let cycle = collect_pages(
            |cursor| async move {
                let next = if cursor.as_deref() == Some("a") {
                    "b"
                } else {
                    "a"
                };
                Ok((vec![next.to_owned()], Some(next.into())))
            },
            String::as_str,
        )
        .await;
        assert!(cycle.unwrap_err().contains("重复"));
        let failed = collect_pages(
            |cursor| async move {
                if cursor.is_none() {
                    Ok((vec!["first".into()], Some("next".into())))
                } else {
                    Err("offline".into())
                }
            },
            String::as_str,
        )
        .await;
        assert_eq!(failed.unwrap_err(), "offline");
    }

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
}

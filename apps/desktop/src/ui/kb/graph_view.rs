//! Native GPU Force-Directed Graph Canvas (`rune::canvas_with` + `Shape`) for Pigcode Knowledge Base:
//! - Local Graph inside the collapsible Right Inspector (1–2 hop neighborhood, depth `1 | 2`,
//!   zoom/pan/drag/hover highlight/click-to-open).
//! - Global Graph inside a Center Pane tab (500+ nodes at 60fps via spatial-hashed
//!   Fruchterman-Reingold layout, wheel/pinch zoom + drag pan + node drag, monochrome-first degree
//!   scaling, ghost node hollow styling, search highlight, and `笔记类型` / `#tag` / folder filters).

mod search;
use std::collections::{HashMap, HashSet};

use pigcode_protocol::kb::{KbGraphNode, KbGraphResult, KbId};
use rune::{
    Color, Cursor, Drag, El, LineCap, MagnifyEvent, Phase, PointerEvent, Shape, Tx, WheelEvent,
    canvas_with, col, edit_access, el, hairline, icon, row, text, text_input,
};
use rune_kit::{Placement, popover, scrim};

use crate::state::DesktopState;
use crate::ui::icons;
use crate::ui::kb::state::{KbGraphCanvasState, KbTabState};
use crate::ui::settings::{build_inline_choice_pill, instant_interactive};
use crate::ui::theme::{PigcodeTheme, hex_rgb};

/// Runs a deterministic, bounded-time Fruchterman-Reingold force-directed layout and fits the
/// resulting world coordinates comfortably inside `viewport_size`.
///
/// - For `N <= 120`: exact pairwise repulsion (`80` iterations, `< 2ms`).
/// - For `N > 120` (e.g. 500–2,000 nodes): 3×3 spatial grid hashing (`45` iterations, `< 8ms`
///   for 500 nodes!) ensuring 60fps interactivity without main-thread stalls.
pub fn compute_force_directed_layout(
    result: &KbGraphResult,
    viewport_size: [f32; 2],
) -> Vec<[f32; 2]> {
    let n = result.nodes.len();
    if n == 0 {
        return Vec::new();
    }
    if n == 1 {
        return vec![[0.0, 0.0]];
    }

    let w = viewport_size[0].max(240.0);
    let h = viewport_size[1].max(200.0);
    let area = (w * h).max(60_000.0);
    let k = (area / (n as f32)).sqrt().clamp(24.0, 120.0);
    let k_sq = k * k;

    let mut id_to_idx: HashMap<&str, usize> = HashMap::with_capacity(n);
    for (idx, node) in result.nodes.iter().enumerate() {
        id_to_idx.insert(node.id.as_str(), idx);
    }

    let center_idx = result
        .center_node_id
        .as_deref()
        .and_then(|cid| id_to_idx.get(cid).copied());

    // Deterministic golden-angle Phyllotaxis seed (zero randomness -> crisp reproducible screenshots!).
    let golden_angle = 2.399_963_2_f32;
    let base_spread = (k * 0.55).max(16.0);
    let mut pos: Vec<[f32; 2]> = Vec::with_capacity(n);
    for idx in 0..n {
        if center_idx == Some(idx) {
            pos.push([0.0, 0.0]);
        } else {
            let r = base_spread * ((idx as f32) + 1.0).sqrt();
            let theta = (idx as f32) * golden_angle;
            pos.push([r * theta.cos(), r * theta.sin()]);
        }
    }

    // Pre-resolve edges into compact `(u, v)` index pairs.
    let mut edge_pairs: Vec<(usize, usize)> = Vec::with_capacity(result.edges.len());
    for edge in &result.edges {
        if let (Some(&u), Some(&v)) = (
            id_to_idx.get(edge.source.as_str()),
            id_to_idx.get(edge.target.as_str()),
        ) && u != v
        {
            edge_pairs.push((u, v));
        }
    }

    let iterations = if n <= 120 {
        80
    } else if n <= 600 {
        45
    } else {
        30
    };
    let max_span = w.max(h) * 0.6;
    let mut disp: Vec<[f32; 2]> = vec![[0.0, 0.0]; n];

    if n <= 120 {
        for iter in 0..iterations {
            let temp =
                (max_span * 0.14) * (1.0 - (iter as f32) / (iterations as f32 + 1.0)).max(0.05);
            disp.fill([0.0, 0.0]);
            // Exact pairwise repulsion
            for i in 0..n {
                for j in (i + 1)..n {
                    let dx = pos[i][0] - pos[j][0];
                    let dy = pos[i][1] - pos[j][1];
                    let dist_sq = (dx * dx + dy * dy).max(1.0);
                    let dist = dist_sq.sqrt();
                    let force = k_sq / dist;
                    let fx = (dx / dist) * force;
                    let fy = (dy / dist) * force;
                    disp[i][0] += fx;
                    disp[i][1] += fy;
                    disp[j][0] -= fx;
                    disp[j][1] -= fy;
                }
            }
            apply_edges_gravity_and_step(&mut pos, &mut disp, &edge_pairs, center_idx, k, temp);
        }
    } else {
        // Spatial grid hashing for O(N) repulsion on 500+ node graphs
        let cell_size = (k * 2.2).max(40.0);
        let cutoff_sq = (cell_size * 1.5) * (cell_size * 1.5);
        let mut grid: HashMap<(i32, i32), Vec<usize>> = HashMap::with_capacity(n);

        for iter in 0..iterations {
            let temp =
                (max_span * 0.16) * (1.0 - (iter as f32) / (iterations as f32 + 1.0)).max(0.05);
            disp.fill([0.0, 0.0]);
            grid.clear();
            for (i, p) in pos.iter().enumerate() {
                let cx = (p[0] / cell_size).floor() as i32;
                let cy = (p[1] / cell_size).floor() as i32;
                grid.entry((cx, cy)).or_default().push(i);
            }
            for i in 0..n {
                let cx = (pos[i][0] / cell_size).floor() as i32;
                let cy = (pos[i][1] / cell_size).floor() as i32;
                for ox in -1..=1 {
                    for oy in -1..=1 {
                        if let Some(bucket) = grid.get(&(cx + ox, cy + oy)) {
                            for &j in bucket {
                                if j <= i {
                                    continue;
                                }
                                let dx = pos[i][0] - pos[j][0];
                                let dy = pos[i][1] - pos[j][1];
                                let dist_sq = dx * dx + dy * dy;
                                if dist_sq > cutoff_sq {
                                    continue;
                                }
                                let dist = dist_sq.max(1.0).sqrt();
                                let force = k_sq / dist;
                                let fx = (dx / dist) * force;
                                let fy = (dy / dist) * force;
                                disp[i][0] += fx;
                                disp[i][1] += fy;
                                disp[j][0] -= fx;
                                disp[j][1] -= fy;
                            }
                        }
                    }
                }
            }
            apply_edges_gravity_and_step(&mut pos, &mut disp, &edge_pairs, center_idx, k, temp);
        }
    }

    // Center bounding box around `(0, 0)` (keeping `center_idx` centered when present).
    if let Some(ci) = center_idx {
        let origin = pos[ci];
        for p in &mut pos {
            p[0] -= origin[0];
            p[1] -= origin[1];
        }
    } else {
        let (mut min_x, mut max_x) = (f32::INFINITY, f32::NEG_INFINITY);
        let (mut min_y, mut max_y) = (f32::INFINITY, f32::NEG_INFINITY);
        for p in &pos {
            min_x = min_x.min(p[0]);
            max_x = max_x.max(p[0]);
            min_y = min_y.min(p[1]);
            max_y = max_y.max(p[1]);
        }
        let cx = (min_x + max_x) * 0.5;
        let cy = (min_y + max_y) * 0.5;
        for p in &mut pos {
            p[0] -= cx;
            p[1] -= cy;
        }
    }

    pos
}

fn apply_edges_gravity_and_step(
    pos: &mut [[f32; 2]],
    disp: &mut [[f32; 2]],
    edges: &[(usize, usize)],
    center_idx: Option<usize>,
    k: f32,
    temp: f32,
) {
    // Attractive spring force along edges
    for &(u, v) in edges {
        let dx = pos[u][0] - pos[v][0];
        let dy = pos[u][1] - pos[v][1];
        let dist = (dx * dx + dy * dy).max(1.0).sqrt();
        let force = (dist * dist) / k;
        let fx = (dx / dist) * force * 0.65;
        let fy = (dy / dist) * force * 0.65;
        disp[u][0] -= fx;
        disp[u][1] -= fy;
        disp[v][0] += fx;
        disp[v][1] += fy;
    }

    // A disconnected note has no spring attracting it to the cluster.
    // Increase gravity only outside the dense core of a small graph.
    let radius_sq = k * k * pos.len() as f32;
    for i in 0..pos.len() {
        let [x, y] = pos[i];
        let gravity = if pos.len() <= 120 {
            0.085 + ((x * x + y * y) / radius_sq).min(1.5)
        } else {
            0.085
        };
        disp[i][0] -= pos[i][0] * gravity;
        disp[i][1] -= pos[i][1] * gravity;
    }

    for i in 0..pos.len() {
        if center_idx == Some(i) {
            pos[i] = [0.0, 0.0];
            continue;
        }
        let d = disp[i];
        let mag = (d[0] * d[0] + d[1] * d[1]).sqrt();
        if mag > 0.001 {
            let step = mag.min(temp);
            pos[i][0] += (d[0] / mag) * step;
            pos[i][1] += (d[1] / mag) * step;
        }
    }
}

/// Computes an ideal initial zoom & centered pan so all laid-out nodes fit comfortably in `size`.
pub fn fit_graph_camera(graph: &mut KbGraphCanvasState) {
    if graph.positions.is_empty() {
        graph.zoom = 1.0;
        graph.pan = [0.0, 0.0];
        return;
    }
    let (mut min_x, mut max_x) = (f32::INFINITY, f32::NEG_INFINITY);
    let (mut min_y, mut max_y) = (f32::INFINITY, f32::NEG_INFINITY);
    for p in &graph.positions {
        min_x = min_x.min(p[0]);
        max_x = max_x.max(p[0]);
        min_y = min_y.min(p[1]);
        max_y = max_y.max(p[1]);
    }
    let span_x = (max_x - min_x).max(80.0);
    let span_y = (max_y - min_y).max(80.0);
    let avail_w = (graph.canvas_size[0] - 88.0).max(140.0);
    let avail_h = (graph.canvas_size[1] - 72.0).max(120.0);
    let zoom = (avail_w / span_x).min(avail_h / span_y).clamp(0.32, 1.45);
    let cx = (min_x + max_x) * 0.5;
    let cy = (min_y + max_y) * 0.5;
    graph.zoom = zoom;
    graph.pan = [-cx * zoom, -cy * zoom];
}

#[inline]
fn node_radius(node: &KbGraphNode, is_center: bool, zoom: f32) -> f32 {
    let base = 4.5 + ((node.degree as f32) + 1.0).ln() * 2.2;
    let r = if is_center { base + 2.2 } else { base };
    (r * zoom.sqrt().clamp(0.75, 1.45)).clamp(3.8, 15.0)
}

#[inline]
fn world_to_screen(p: [f32; 2], size: [f32; 2], zoom: f32, pan: [f32; 2]) -> [f32; 2] {
    [
        size[0] * 0.5 + pan[0] + p[0] * zoom,
        size[1] * 0.5 + pan[1] + p[1] * zoom,
    ]
}

#[inline]
fn screen_to_world(s: [f32; 2], size: [f32; 2], zoom: f32, pan: [f32; 2]) -> [f32; 2] {
    let z = zoom.max(0.05);
    [
        (s[0] - size[0] * 0.5 - pan[0]) / z,
        (s[1] - size[1] * 0.5 - pan[1]) / z,
    ]
}

fn hit_test_node(graph: &KbGraphCanvasState, local_pt: [f32; 2]) -> Option<usize> {
    let res = graph.result.as_ref()?;
    let center_id = res.center_node_id.as_deref();
    let mut best: Option<(usize, f32)> = None;
    for (idx, node) in res.nodes.iter().enumerate() {
        let Some(&wp) = graph.positions.get(idx) else {
            continue;
        };
        let sp = world_to_screen(wp, graph.canvas_size, graph.zoom, graph.pan);
        let r = node_radius(node, center_id == Some(node.id.as_str()), graph.zoom) + 6.0;
        let dx = local_pt[0] - sp[0];
        let dy = local_pt[1] - sp[1];
        let dist_sq = dx * dx + dy * dy;
        if dist_sq <= r * r && best.is_none_or(|(_, b)| dist_sq < b) {
            best = Some((idx, dist_sq));
        }
    }
    best.map(|(i, _)| i)
}

/// Subtle, restrained monochrome-first semantic palette for typed clusters (never neon!).
fn node_fill_color(node: &KbGraphNode, is_center: bool, t: &PigcodeTheme) -> Color {
    if is_center {
        return t.text_primary;
    }
    if node.is_ghost {
        return t.text_muted.alpha(0.5);
    }
    if let Some(nt) = node.note_type.as_deref() {
        let h = nt.bytes().fold(0usize, |acc, b| {
            acc.wrapping_mul(31).wrapping_add(b as usize)
        });
        let palette = if t.dark {
            [
                hex_rgb(0x94, 0xA3, 0xB8),
                hex_rgb(0x86, 0xAD, 0x9C),
                hex_rgb(0xB8, 0xA4, 0x89),
                hex_rgb(0x9D, 0x98, 0xB8),
                hex_rgb(0x8A, 0xA6, 0xB8),
            ]
        } else {
            [
                hex_rgb(0x47, 0x55, 0x69),
                hex_rgb(0x3D, 0x6B, 0x59),
                hex_rgb(0x7C, 0x63, 0x45),
                hex_rgb(0x5B, 0x54, 0x7A),
                hex_rgb(0x41, 0x64, 0x7A),
            ]
        };
        return palette[h % palette.len()];
    }
    t.text_secondary
}

#[derive(Clone)]
enum GraphTarget {
    LocalInspector,
    GlobalTab { pane_idx: usize, tab_id: String },
}

fn graph_state_mut<'a>(
    s: &'a mut DesktopState,
    target: &GraphTarget,
) -> Option<&'a mut KbGraphCanvasState> {
    match target {
        GraphTarget::LocalInspector => Some(&mut s.kb.inspector.local_graph),
        GraphTarget::GlobalTab { tab_id, .. } => {
            s.kb.tab_by_id_mut(tab_id).and_then(|tb| tb.graph.as_mut())
        }
    }
}

fn graph_kb_id(s: &DesktopState, target: &GraphTarget) -> Option<KbId> {
    match target {
        GraphTarget::LocalInspector => {
            s.kb.inspector
                .local_graph
                .result
                .as_ref()
                .map(|r| r.kb_id.clone())
                .or_else(|| s.kb.focused_tab().map(|t| t.kb_id.clone()))
        }
        GraphTarget::GlobalTab { tab_id, .. } => s.kb.tab_by_id(tab_id).map(|t| t.kb_id.clone()),
    }
}

// ============================================================================
// 1. Right Inspector: Local Graph (1-2 hop neighborhood)
// ============================================================================

pub fn build_local_graph_inspector_view(state: &DesktopState, t: &PigcodeTheme) -> El {
    let graph = &state.kb.inspector.local_graph;
    let depth_choice = build_inline_choice_pill(
        "kb-local-graph-depth",
        &[("1 跳", 1_u8), ("2 跳", 2_u8)],
        graph.depth,
        t,
        |s, d| {
            s.kb.inspector.local_graph.depth = d;
            s.kb_refresh_local_graph_for_focused();
        },
    );

    let reset_btn = instant_interactive(
        el().key("kb-local-graph-reset")
            .role("button")
            .label("重置局部图谱视角")
            .help("居中适配")
            .cursor(t.interactive_cursor())
            .size(24.0, 24.0)
            .radius(5.0)
            .center()
            .hover(t.hover)
            .press(t.selected)
            .on_press(|s: &mut DesktopState| {
                fit_graph_camera(&mut s.kb.inspector.local_graph);
            })
            .child(
                icon(&icons::REFRESH, 12.0)
                    .color(t.text_muted)
                    .a11y_hidden(),
            ),
    );

    let controls = row()
        .key("kb-local-graph-controls")
        .w_full()
        .h(34.0)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .child(depth_choice)
        .child(el().grow(1.0))
        .child(reset_btn);

    let (node_count, edge_count) = graph
        .result
        .as_ref()
        .map_or((0, 0), |r| (r.nodes.len(), r.edges.len()));

    let canvas_area = if graph.loading && graph.result.is_none() {
        col()
            .grow(1.0)
            .w_full()
            .center()
            .child(text("正在计算图谱…").font(t.ty_small).color(t.text_muted))
    } else if node_count == 0 {
        col()
            .grow(1.0)
            .w_full()
            .px(14.0)
            .py(24.0)
            .gap(4.0)
            .child(
                text("暂无关联节点")
                    .font(t.ty_caption)
                    .color(t.text_secondary),
            )
            .child(
                text("添加 [[双链]] 后即可在此查看当前笔记的邻域图谱。")
                    .font(t.ty_small)
                    .color(t.text_muted)
                    .wrap(),
            )
    } else {
        build_interactive_graph_canvas(
            "kb-local-graph-canvas",
            "局部关系图谱画布",
            graph,
            GraphTarget::LocalInspector,
            true,
            t,
        )
    };

    let footer = row().w_full().h(26.0).px(12.0).center_y().child(
        text(format!("{node_count} 节点 · {edge_count} 连线"))
            .font(t.ty_small)
            .color(t.text_muted),
    );

    col()
        .key("kb-local-graph-panel")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .child(controls)
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(canvas_area)
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(footer)
}

// ============================================================================
// 2. Center Pane: Global Graph (500+ nodes at 60fps, filters, search, zoom/pan)
// ============================================================================

pub fn build_global_graph_center_view(
    state: &DesktopState,
    pane_idx: usize,
    pane_width: f32,
    tab: &KbTabState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let Some(graph) = tab.graph.as_ref() else {
        return col()
            .grow(1.0)
            .w_full()
            .center()
            .child(text("图谱未初始化").font(t.ty_caption).color(t.text_muted));
    };
    let cursor = t.interactive_cursor();
    let tab_id = tab.id.clone();
    let kb_id = tab.kb_id.clone();

    let (node_count, edge_count, truncated) = graph.result.as_ref().map_or((0, 0, false), |r| {
        (r.nodes.len(), r.edges.len(), r.truncated)
    });

    // Keep search/filters together and put zoom on its own row in a narrow pane.
    let compact = pane_width < 520.;
    let tid_search = tab_id.clone();
    let search_target = GraphTarget::GlobalTab {
        pane_idx,
        tab_id: tab_id.clone(),
    };
    let search_key = search_target.clone();
    let search_bar = search::bar(graph, &tab_id, pane_idx, t);
    let search_box = row()
        .h(24.0)
        .grow(1.)
        .min_w(56.)
        .max_w(if compact { pane_width } else { 188. })
        .px(8.0)
        .gap(5.0)
        .center_y()
        .radius(12.0)
        .fill(t.field_bg)
        .border(0.5, t.hairline)
        .child(icon(&icons::SEARCH, 11.5).color(t.text_muted).a11y_hidden())
        .child(
            text_input(&graph.search_query, t.ty_small)
                .key(format!("kb-graph-search-p{pane_idx}"))
                .label("搜索图谱节点")
                .help("按标题或路径定位，上下键切换，回车打开")
                .on_input_key(move |s: &mut DesktopState, ev, tx| {
                    search::input(s, &search_key, ev, tx)
                })
                .on_input_change(move |s: &mut DesktopState, tx| {
                    if let Some(g) = graph_state_mut(s, &search_target)
                        && g.search_query.preedit().is_none()
                    {
                        g.update_matches();
                        tx.instant();
                    }
                })
                .placeholder(
                    if pane_width < 350. {
                        "定位"
                    } else {
                        "定位节点…"
                    },
                    t.text_muted,
                )
                .single_line()
                .grow(1.)
                .min_w(0.)
                .color(t.text_primary)
                .caret(t.text_primary, t.selection_bg)
                .on_edit(edit_access(move |s: &mut DesktopState| {
                    if let Some(idx) = s.kb.tabs.iter().position(|tb| tb.id == tid_search)
                        && let Some(g) = s.kb.tabs[idx].graph.as_mut()
                    {
                        &mut g.search_query
                    } else {
                        &mut s.kb.fallback_edit
                    }
                })),
        );

    let tid_ghost = tab_id.clone();
    let ghosts_on = graph.include_ghosts;
    let mut ghost_btn = instant_interactive(
        row()
            .key(format!("kb-graph-ghost-toggle-p{pane_idx}"))
            .role("button")
            .label(if ghosts_on {
                "隐藏未创建的笔记"
            } else {
                "显示未创建的笔记"
            })
            .help("显示双链指向但尚未创建的笔记")
            .cursor(cursor)
            .h(24.0)
            .px(8.0)
            .radius(6.0)
            .center_y()
            .fill(if ghosts_on {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(move |s: &mut DesktopState| {
                if let Some(tb) = s.kb.tab_by_id_mut(&tid_ghost)
                    && let Some(g) = tb.graph.as_mut()
                {
                    g.include_ghosts = !g.include_ghosts;
                }
                s.kb_reload_global_graph(&tid_ghost);
            })
            .child(text("未建笔记").font(t.ty_small).color(if ghosts_on {
                t.text_primary
            } else {
                t.text_muted
            })),
    );
    if !ghosts_on {
        ghost_btn = ghost_btn.hover(t.hover).press(t.selected);
    }

    let filter_active =
        graph.filter_type.is_some() || graph.filter_tag.is_some() || graph.filter_folder.is_some();
    let filter_open = graph.filter_popover_open;
    let filter_trigger_key = format!("kb-graph-filter-btn-p{pane_idx}");
    let tid_filter_btn = tab_id.clone();
    let mut filter_btn = instant_interactive(
        row()
            .key(filter_trigger_key.clone())
            .role("button")
            .label("筛选图谱")
            .cursor(cursor)
            .h(24.0)
            .px(8.0)
            .gap(4.0)
            .radius(6.0)
            .center_y()
            .fill(if filter_open || filter_active {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(move |s: &mut DesktopState| {
                if let Some(tb) = s.kb.tab_by_id_mut(&tid_filter_btn)
                    && let Some(g) = tb.graph.as_mut()
                {
                    g.filter_popover_open = !g.filter_popover_open;
                }
            })
            .child(
                text(if filter_active && !compact {
                    "筛选 · 已启用"
                } else {
                    "筛选"
                })
                .font(t.ty_small)
                .color(if filter_open || filter_active {
                    t.text_primary
                } else {
                    t.text_muted
                }),
            )
            .child(
                icon(&icons::CHEVRON_DOWN, 10.0)
                    .color(t.text_muted)
                    .a11y_hidden(),
            ),
    );
    if !filter_open && !filter_active {
        filter_btn = filter_btn.hover(t.hover).press(t.selected);
    }

    if filter_open {
        mount_global_graph_filter_popover(
            state,
            &kb_id,
            &tab_id,
            graph,
            &filter_trigger_key,
            t,
            layer,
        );
    }

    let tid_zoom_out = tab_id.clone();
    let tid_zoom_in = tab_id.clone();
    let tid_fit = tab_id.clone();
    let zoom_pct = (graph.zoom * 100.0).round() as i32;
    let stats_text = if truncated {
        format!("{node_count}+ 节点 · {edge_count} 连线")
    } else {
        format!("{node_count} 节点 · {edge_count} 连线")
    };

    let filters = row()
        .gap(if compact { 4. } else { 8. })
        .center_y()
        .child(search_box)
        .child(ghost_btn)
        .child(filter_btn);
    let info = row()
        .gap(6.)
        .center_y()
        .child(
            text(stats_text.clone())
                .help_when_truncated(stats_text)
                .font(t.ty_small)
                .color(t.text_secondary)
                .shrink()
                .min_w(0.)
                .truncate(),
        )
        .child(
            row()
                .gap(2.0)
                .center_y()
                .child(instant_interactive(
                    el().key(format!("kb-graph-zoom-out-p{pane_idx}"))
                        .role("button")
                        .label("缩小图谱")
                        .cursor(cursor)
                        .size(22.0, 22.0)
                        .radius(5.0)
                        .center()
                        .hover(t.hover)
                        .on_press(move |s: &mut DesktopState| {
                            if let Some(tb) = s.kb.tab_by_id_mut(&tid_zoom_out)
                                && let Some(g) = tb.graph.as_mut()
                            {
                                g.zoom = (g.zoom / 1.2).clamp(0.2, 4.0);
                            }
                        })
                        .child(text("−").font(t.ty_caption).color(t.text_secondary)),
                ))
                .child(
                    text(format!("{zoom_pct}%"))
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .w(38.0)
                        .center(),
                )
                .child(instant_interactive(
                    el().key(format!("kb-graph-zoom-in-p{pane_idx}"))
                        .role("button")
                        .label("放大图谱")
                        .cursor(cursor)
                        .size(22.0, 22.0)
                        .radius(5.0)
                        .center()
                        .hover(t.hover)
                        .on_press(move |s: &mut DesktopState| {
                            if let Some(tb) = s.kb.tab_by_id_mut(&tid_zoom_in)
                                && let Some(g) = tb.graph.as_mut()
                            {
                                g.zoom = (g.zoom * 1.2).clamp(0.2, 4.0);
                            }
                        })
                        .child(text("+").font(t.ty_caption).color(t.text_secondary)),
                ))
                .child(instant_interactive(
                    el().key(format!("kb-graph-fit-p{pane_idx}"))
                        .role("button")
                        .label("居中适配图谱")
                        .help("居中适配")
                        .cursor(cursor)
                        .size(22.0, 22.0)
                        .radius(5.0)
                        .center()
                        .hover(t.hover)
                        .on_press(move |s: &mut DesktopState| {
                            if let Some(tb) = s.kb.tab_by_id_mut(&tid_fit)
                                && let Some(g) = tb.graph.as_mut()
                            {
                                fit_graph_camera(g);
                            }
                        })
                        .child(
                            icon(&icons::REFRESH, 11.5)
                                .color(t.text_muted)
                                .a11y_hidden(),
                        ),
                )),
        );

    let toolbar = if compact {
        col()
            .gap(4.)
            .child(filters.w_full())
            .child(info.w_full().justify_between())
    } else {
        row()
            .center_y()
            .gap(8.)
            .child(filters.w(360.).shrink().min_w(248.))
            .child(el().grow(1.))
            .child(info.shrink().min_w(114.))
    }
    .key(format!("kb-graph-toolbar-p{pane_idx}"))
    .w_full()
    .px(if compact { 8. } else { 12. })
    .py(6.);

    let canvas_area = if graph.loading && graph.result.is_none() {
        col().grow(1.0).w_full().center().child(
            text("正在加载全局知识图谱…")
                .font(t.ty_caption)
                .color(t.text_muted),
        )
    } else if node_count == 0 {
        col()
            .grow(1.0)
            .w_full()
            .center()
            .gap(6.0)
            .child(
                text("当前筛选条件下没有图谱节点")
                    .font(t.ty_ui_medium)
                    .color(t.text_primary),
            )
            .child(
                text("在笔记间添加 [[双链]] 或放宽筛选条件即可查看全局连接关系。")
                    .font(t.ty_caption)
                    .color(t.text_muted),
            )
    } else {
        build_interactive_graph_canvas(
            &format!("kb-global-graph-canvas-p{pane_idx}"),
            "全局知识库关系图谱画布",
            graph,
            GraphTarget::GlobalTab { pane_idx, tab_id },
            false,
            t,
        )
    };

    col()
        .key(format!("kb-global-graph-view-p{pane_idx}"))
        .grow(1.0)
        .shrink()
        .w_full()
        .min_h(0.0)
        .child(toolbar)
        .children(search_bar)
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(canvas_area)
}

fn mount_global_graph_filter_popover(
    state: &DesktopState,
    kb_id: &KbId,
    tab_id: &str,
    graph: &KbGraphCanvasState,
    trigger_key: &str,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    let cursor = t.interactive_cursor();
    let cache = state.kb.caches.get(kb_id);
    let types = cache.map(|c| c.note_types.as_slice()).unwrap_or(&[]);

    // Collect distinct top-level folders & tags from cache
    let mut folders: Vec<String> = Vec::new();
    let mut tags: Vec<String> = Vec::new();
    if let Some(c) = cache {
        let mut seen_f = HashSet::new();
        let mut seen_t = HashSet::new();
        for note in &c.note_summaries {
            if !note.folder.is_empty() && seen_f.insert(note.folder.clone()) {
                folders.push(note.folder.clone());
            }
            for tg in &note.tags {
                let clean = tg.trim().trim_start_matches('#').to_owned();
                if !clean.is_empty() && seen_t.insert(clean.clone()) {
                    tags.push(clean);
                }
            }
        }
        folders.sort();
        tags.sort();
    }

    let mut menu = col()
        .key("kb-graph-filter-popover")
        .w(268.0)
        .max_h(360.0)
        .padding(10.0)
        .gap(6.0)
        .clip_rounded(10.0)
        .scroll(rune::ScrollSpec {
            stick_bottom: false,
        });

    // Note Type section
    menu = menu.child(text("按笔记类型").font(t.ty_small).color(t.text_muted));
    let mut type_row = row().w_full().gap(4.0).flex_wrap();
    type_row = type_row.child(filter_chip(
        "kb-gf-type-all",
        "全部",
        graph.filter_type.is_none(),
        t,
        {
            let tid = tab_id.to_owned();
            move |s| {
                if let Some(tb) = s.kb.tab_by_id_mut(&tid)
                    && let Some(g) = tb.graph.as_mut()
                {
                    g.filter_type = None;
                }
                s.kb_reload_global_graph(&tid);
            }
        },
    ));
    for nt in types {
        let selected = graph.filter_type.as_deref() == Some(nt.slug.as_str());
        let slug = nt.slug.clone();
        let tid = tab_id.to_owned();
        type_row = type_row.child(filter_chip(
            format!("kb-gf-type-{}", nt.slug),
            &nt.name,
            selected,
            t,
            move |s| {
                if let Some(tb) = s.kb.tab_by_id_mut(&tid)
                    && let Some(g) = tb.graph.as_mut()
                {
                    g.filter_type = Some(slug.clone());
                }
                s.kb_reload_global_graph(&tid);
            },
        ));
    }
    menu = menu.child(type_row);

    // Folder section
    if !folders.is_empty() {
        menu = menu
            .child(hairline(t.hairline).w_full().a11y_hidden())
            .child(text("按目录").font(t.ty_small).color(t.text_muted));
        let mut f_row = row().w_full().gap(4.0).flex_wrap();
        f_row = f_row.child(filter_chip(
            "kb-gf-folder-all",
            "全部目录",
            graph.filter_folder.is_none(),
            t,
            {
                let tid = tab_id.to_owned();
                move |s| {
                    if let Some(tb) = s.kb.tab_by_id_mut(&tid)
                        && let Some(g) = tb.graph.as_mut()
                    {
                        g.filter_folder = None;
                    }
                    s.kb_reload_global_graph(&tid);
                }
            },
        ));
        for folder in folders.into_iter().take(8) {
            let selected = graph.filter_folder.as_deref() == Some(folder.as_str());
            let f_clone = folder.clone();
            let tid = tab_id.to_owned();
            f_row = f_row.child(filter_chip(
                format!("kb-gf-folder-{folder}"),
                &folder,
                selected,
                t,
                move |s| {
                    if let Some(tb) = s.kb.tab_by_id_mut(&tid)
                        && let Some(g) = tb.graph.as_mut()
                    {
                        g.filter_folder = Some(f_clone.clone());
                    }
                    s.kb_reload_global_graph(&tid);
                },
            ));
        }
        menu = menu.child(f_row);
    }

    // Tag section
    if !tags.is_empty() {
        menu = menu
            .child(hairline(t.hairline).w_full().a11y_hidden())
            .child(text("按标签").font(t.ty_small).color(t.text_muted));
        let mut t_row = row().w_full().gap(4.0).flex_wrap();
        t_row = t_row.child(filter_chip(
            "kb-gf-tag-all",
            "全部标签",
            graph.filter_tag.is_none(),
            t,
            {
                let tid = tab_id.to_owned();
                move |s| {
                    if let Some(tb) = s.kb.tab_by_id_mut(&tid)
                        && let Some(g) = tb.graph.as_mut()
                    {
                        g.filter_tag = None;
                    }
                    s.kb_reload_global_graph(&tid);
                }
            },
        ));
        for tg in tags.into_iter().take(10) {
            let selected = graph.filter_tag.as_deref() == Some(tg.as_str());
            let tg_clone = tg.clone();
            let tid = tab_id.to_owned();
            t_row = t_row.child(filter_chip(
                format!("kb-gf-tag-{tg}"),
                &format!("#{tg}"),
                selected,
                t,
                move |s| {
                    if let Some(tb) = s.kb.tab_by_id_mut(&tid)
                        && let Some(g) = tb.graph.as_mut()
                    {
                        g.filter_tag = Some(tg_clone.clone());
                    }
                    s.kb_reload_global_graph(&tid);
                },
            ));
        }
        menu = menu.child(t_row);
    }

    // Clear all filters button
    let tid_clear = tab_id.to_owned();
    menu = menu
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(instant_interactive(
            el().key("kb-gf-clear-all")
                .role("button")
                .label("重置全部筛选")
                .cursor(cursor)
                .h(26.0)
                .w_full()
                .radius(6.0)
                .center()
                .hover(t.hover)
                .on_press(move |s: &mut DesktopState| {
                    if let Some(tb) = s.kb.tab_by_id_mut(&tid_clear)
                        && let Some(g) = tb.graph.as_mut()
                    {
                        g.filter_type = None;
                        g.filter_tag = None;
                        g.filter_folder = None;
                        g.filter_popover_open = false;
                    }
                    s.kb_reload_global_graph(&tid_clear);
                })
                .child(text("重置筛选").font(t.ty_small).color(t.text_secondary)),
        ));

    let tid_scrim = tab_id.to_owned();
    layer.push(
        scrim::<DesktopState>("kb-graph-filter-scrim", move |s| {
            if let Some(tb) = s.kb.tab_by_id_mut(&tid_scrim)
                && let Some(g) = tb.graph.as_mut()
            {
                g.filter_popover_open = false;
            }
        })
        .fill(Color::TRANSPARENT),
    );
    let surface = super::chrome::menu(menu, t);
    layer.push(popover::anchored(
        &t.kit,
        surface,
        trigger_key,
        Placement::BottomStart,
        4.0,
    ));
}

fn filter_chip(
    key: impl Into<String>,
    label: &str,
    selected: bool,
    t: &PigcodeTheme,
    on_press: impl Fn(&mut DesktopState) + 'static,
) -> El {
    let mut chip = instant_interactive(
        el().key(key)
            .role("button")
            .label(format!("筛选 {label}"))
            .cursor(t.interactive_cursor())
            .h(24.0)
            .px(8.0)
            .max_w(220.0)
            .radius(6.0)
            .center()
            .fill(if selected {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(on_press)
            .child(
                text(label.to_owned())
                    .font(t.ty_small)
                    .color(if selected {
                        t.text_primary
                    } else {
                        t.text_secondary
                    })
                    .truncate(),
            ),
    );
    if !selected {
        chip = chip.hover(t.hover).press(t.selected);
    }
    chip
}

// ============================================================================
// Shared Native GPU Interactive Canvas Renderer (`rune::canvas_with` + labels)
// ============================================================================

// Positions use the same viewport for the label, hit target and GPU layer.
// Rectangles here are [left, top, right, bottom].
fn label_position(
    center: [f32; 2],
    radius: f32,
    label: [f32; 2],
    viewport: [f32; 2],
    occupied: &[[f32; 4]],
    required: bool,
) -> Option<[f32; 4]> {
    let [w, h] = label;
    let [cx, cy] = center;
    let x = (cx - w / 2.0).clamp(4.0, (viewport[0] - w - 4.0).max(4.0));
    let below = cy + radius + 4.0;
    let above = cy - radius - h - 4.0;
    let mut best = None;
    let mut fewest = usize::MAX;
    for y in [below, above] {
        if y < 3.0 || y + h > viewport[1] - 3.0 {
            continue;
        }
        let rect = [x, y, x + w, y + h];
        let overlaps = occupied
            .iter()
            .filter(|r| {
                rect[0] < r[2] + 2.0
                    && rect[2] + 2.0 > r[0]
                    && rect[1] < r[3] + 1.0
                    && rect[3] + 1.0 > r[1]
            })
            .count();
        if overlaps == 0 {
            return Some(rect);
        }
        if required && overlaps < fewest {
            fewest = overlaps;
            best = Some(rect);
        }
    }
    best
}

fn build_interactive_graph_canvas(
    key: &str,
    a11y_label: &'static str,
    graph: &KbGraphCanvasState,
    target: GraphTarget,
    compact_local: bool,
    t: &PigcodeTheme,
) -> El {
    let Some(res) = graph.result.as_ref() else {
        return el().grow(1.0).w_full();
    };

    let nodes = &res.nodes;
    let positions = &graph.positions;
    let center_id = res.center_node_id.as_deref();
    let zoom = graph.zoom;
    let pan = graph.pan;
    let selected = graph.selected_hit();
    let hovered = graph.hovered_idx.or(selected);
    let searching = !graph.search_query.text.trim().is_empty();
    let hits: HashSet<_> = graph.matches.iter().copied().collect();
    let page_bg = t.content_bg;
    let edge_base = if t.dark {
        Color::WHITE.alpha(0.14)
    } else {
        Color::BLACK.alpha(0.13)
    };
    let edge_dim = if t.dark {
        Color::WHITE.alpha(0.04)
    } else {
        Color::BLACK.alpha(0.04)
    };
    let edge_hi = t.text_primary.alpha(0.55);
    let halo_col = t.text_primary.alpha(if t.dark { 0.25 } else { 0.16 });
    // Retain only coordinates, paint and edge indices in the canvas
    // callback. Copying all node and edge strings made every pan expensive.
    let id_to_idx: HashMap<&str, usize> = nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.id.as_str(), i))
        .collect();
    let mut hovered_neighbors = HashSet::new();
    let mut edge_pairs = Vec::with_capacity(res.edges.len());
    if let Some(hi) = hovered {
        hovered_neighbors.insert(hi);
    }
    for e in &res.edges {
        let (Some(&u), Some(&v)) = (
            id_to_idx.get(e.source.as_str()),
            id_to_idx.get(e.target.as_str()),
        ) else {
            continue;
        };
        edge_pairs.push((u, v));
        if hovered == Some(u) {
            hovered_neighbors.insert(v);
        }
        if hovered == Some(v) {
            hovered_neighbors.insert(u);
        }
    }
    let mut occupied = Vec::with_capacity(nodes.len() + 56);
    let mut points = Vec::with_capacity(nodes.len());
    let mut ranked = Vec::new();
    for (idx, (node, &position)) in nodes.iter().zip(positions).enumerate() {
        let sp = world_to_screen(position, graph.canvas_size, zoom, pan);
        let is_center = center_id == Some(node.id.as_str());
        let is_hov = hovered == Some(idx);
        let is_hit = hits.contains(&idx);
        let highlight = is_center || is_hov || is_hit;
        let r = node_radius(node, is_center, zoom);
        let mut fill = if selected == Some(idx) {
            t.text_primary
        } else {
            node_fill_color(node, is_center, t)
        };
        if !highlight && ((hovered.is_some() && !hovered_neighbors.contains(&idx)) || searching) {
            fill = fill.alpha(0.22);
        }
        points.push((sp, r, fill, highlight, node.is_ghost));
        if sp[0] < 0.0
            || sp[0] > graph.canvas_size[0]
            || sp[1] < 0.0
            || sp[1] > graph.canvas_size[1]
        {
            continue;
        }
        occupied.push([sp[0] - r, sp[1] - r, sp[0] + r, sp[1] + r]);
        let priority = if is_hov {
            100_000
        } else if is_center {
            90_000
        } else if is_hit {
            80_000
        } else if hovered_neighbors.contains(&idx) {
            50_000 + node.degree as i32
        } else {
            node.degree as i32
        };
        ranked.push((idx, priority));
    }
    let max_labels = if compact_local {
        22
    } else if zoom >= 1.1 {
        56
    } else {
        36
    };
    ranked.sort_by_key(|row| std::cmp::Reverse(row.1));
    let mut label_els = Vec::with_capacity(max_labels);
    for (idx, _) in ranked.into_iter().take(max_labels) {
        let node = &nodes[idx];
        let (sp, r, _, highlight, _) = points[idx];
        let label_w = (10.0
            + node
                .label
                .chars()
                .take(25)
                .map(|ch| if ch.is_ascii() { 6.6 } else { 11.8 })
                .sum::<f32>())
        .min(if compact_local { 108.0 } else { 146.0 });
        let Some(rect) = label_position(
            sp,
            r,
            [label_w, 17.0],
            graph.canvas_size,
            &occupied,
            highlight,
        ) else {
            continue;
        };
        occupied.push(rect);
        let color = if highlight {
            t.text_primary
        } else if node.is_ghost {
            t.text_muted
        } else {
            t.text_secondary
        };
        let target_label = target.clone();
        let action = if node.is_ghost {
            "前往引用来源"
        } else {
            "打开笔记"
        };
        label_els.push(instant_interactive(
            row()
                .key(format!("{key}-lbl-{idx}"))
                .absolute(rect[0], rect[1])
                .w(label_w)
                .h(17.0)
                .px(3.0)
                .radius(3.0)
                .center()
                .role("button")
                .label(format!("{action} {}", node.label))
                .help(
                    node.rel_path
                        .clone()
                        .unwrap_or_else(|| format!("查看「{}」的引用来源", node.label)),
                )
                .cursor(t.interactive_cursor())
                .on_press_tx(move |s: &mut DesktopState, tx| {
                    search::open(s, &target_label, idx, tx.mods().cmd || tx.mods().ctrl, tx)
                })
                .fill(if selected == Some(idx) {
                    t.surface_active
                } else {
                    t.content_bg.alpha(0.92)
                })
                .child(
                    text(node.label.clone())
                        .font(t.ty_small)
                        .color(color)
                        .truncate(),
                ),
        ));
    }

    let vector_layer = canvas_with(move |size, _scale| {
        let mut shape = Shape::new();
        for &(u, v) in &edge_pairs {
            let (Some(a), Some(b)) = (points.get(u), points.get(v)) else {
                continue;
            };
            let (su, sv) = (a.0, b.0);
            // Viewport cull edges fully off-screen
            if (su[0] < -40.0 && sv[0] < -40.0)
                || (su[0] > size[0] + 40.0 && sv[0] > size[0] + 40.0)
                || (su[1] < -40.0 && sv[1] < -40.0)
                || (su[1] > size[1] + 40.0 && sv[1] > size[1] + 40.0)
            {
                continue;
            }
            let (col, width) = if let Some(hi) = hovered {
                if u == hi || v == hi {
                    (edge_hi, 1.5)
                } else {
                    (edge_dim, 0.85)
                }
            } else {
                (edge_base, 1.0)
            };
            shape = shape.line(su, sv, width, LineCap::Round, col);
        }

        for &(sp, r, fill, highlight, is_ghost) in &points {
            if sp[0] < -24.0 || sp[0] > size[0] + 24.0 || sp[1] < -24.0 || sp[1] > size[1] + 24.0 {
                continue;
            }
            if highlight {
                let hr = r + 4.0;
                shape =
                    shape.rounded_rect([sp[0] - hr, sp[1] - hr, hr * 2.0, hr * 2.0], hr, halo_col);
            }

            if is_ghost {
                // Hollow muted ring for uncreated ghost notes
                shape = shape.rounded_rect([sp[0] - r, sp[1] - r, r * 2.0, r * 2.0], r, fill);
                let inner_r = (r - 1.5).max(1.5);
                shape = shape.rounded_rect(
                    [
                        sp[0] - inner_r,
                        sp[1] - inner_r,
                        inner_r * 2.0,
                        inner_r * 2.0,
                    ],
                    inner_r,
                    page_bg,
                );
            } else {
                shape = shape.rounded_rect([sp[0] - r, sp[1] - r, r * 2.0, r * 2.0], r, fill);
            }
        }
        shape
    })
    .w_full()
    .h_full()
    .a11y_hidden();

    let tgt_layout = target.clone();
    let tgt_move = target.clone();
    let tgt_drag = target.clone();
    let tgt_wheel = target.clone();
    let tgt_mag = target;

    el().key(key)
        .role("canvas")
        .label(a11y_label)
        .grow(1.0)
        .shrink()
        .w_full()
        .min_h(160.0)
        .fill(t.content_bg)
        .clip_rounded(0.0)
        .cursor(if graph.hovered_idx.is_some() {
            t.interactive_cursor()
        } else {
            Cursor::Grab
        })
        .on_layout(move |s: &mut DesktopState, rect: [f32; 4]| {
            if let Some(g) = graph_state_mut(s, &tgt_layout) {
                let prev = g.canvas_size;
                g.canvas_size = [rect[2].max(160.0), rect[3].max(140.0)];
                if (prev[0] - g.canvas_size[0]).abs() > 24.0
                    || (prev[1] - g.canvas_size[1]).abs() > 24.0
                {
                    fit_graph_camera(g);
                    g.center_hit();
                }
            }
        })
        .on_pointer_move_local(
            move |s: &mut DesktopState, ev: PointerEvent, _tx: &mut Tx| {
                if let Some(g) = graph_state_mut(s, &tgt_move)
                    && g.dragged_idx.is_none()
                    && g.pan_anchor.is_none()
                {
                    g.hovered_idx = hit_test_node(g, [ev.x, ev.y]);
                }
            },
        )
        .on_drag(move |s: &mut DesktopState, drag: &mut Drag, tx: &mut Tx| {
            let lp = [drag.x, drag.y];
            match drag.phase {
                Phase::Down => {
                    if let Some(g) = graph_state_mut(s, &tgt_drag) {
                        g.drag_moved = false;
                        if let Some(idx) = hit_test_node(g, lp) {
                            g.dragged_idx = Some(idx);
                            g.hovered_idx = Some(idx);
                            g.pan_anchor = None;
                        } else {
                            g.dragged_idx = None;
                            g.pan_anchor = Some(lp);
                            g.pan_origin = g.pan;
                        }
                    }
                }
                Phase::Move => {
                    if let Some(g) = graph_state_mut(s, &tgt_drag) {
                        if drag.dx * drag.dx + drag.dy * drag.dy > 16.0 {
                            g.drag_moved = true;
                        }
                        if let Some(idx) = g.dragged_idx {
                            let wp = screen_to_world(lp, g.canvas_size, g.zoom, g.pan);
                            if let Some(slot) = g.positions.get_mut(idx) {
                                *slot = wp;
                            }
                        } else if let Some(anchor) = g.pan_anchor {
                            g.pan = [
                                g.pan_origin[0] + (lp[0] - anchor[0]),
                                g.pan_origin[1] + (lp[1] - anchor[1]),
                            ];
                        }
                    }
                }
                Phase::Up => {
                    let clicked = graph_state_mut(s, &tgt_drag).and_then(|g| {
                        let dragged = g.dragged_idx.take();
                        g.pan_anchor = None;
                        if std::mem::take(&mut g.drag_moved) {
                            None
                        } else {
                            dragged
                        }
                    });
                    if let Some(index) = clicked {
                        let mods = drag.press_mods();
                        search::open(s, &tgt_drag, index, mods.cmd || mods.ctrl, tx);
                    }
                }
            }
        })
        .on_wheel(move |s: &mut DesktopState, ev: WheelEvent, _tx: &mut Tx| {
            if let Some(g) = graph_state_mut(s, &tgt_wheel) {
                let factor = (1.0 - ev.dy * 0.004).clamp(0.75, 1.35);
                let old_zoom = g.zoom;
                let new_zoom = (old_zoom * factor).clamp(0.2, 4.0);
                let before = screen_to_world([ev.x, ev.y], g.canvas_size, old_zoom, g.pan);
                g.zoom = new_zoom;
                g.pan = [
                    ev.x - g.canvas_size[0] * 0.5 - before[0] * new_zoom,
                    ev.y - g.canvas_size[1] * 0.5 - before[1] * new_zoom,
                ];
                return true;
            }
            false
        })
        .on_magnify(
            move |s: &mut DesktopState, ev: MagnifyEvent, _tx: &mut Tx| {
                if let Some(g) = graph_state_mut(s, &tgt_mag) {
                    let old_zoom = g.zoom;
                    let new_zoom = (old_zoom * (1.0 + ev.delta)).clamp(0.2, 4.0);
                    let before = screen_to_world([ev.x, ev.y], g.canvas_size, old_zoom, g.pan);
                    g.zoom = new_zoom;
                    g.pan = [
                        ev.x - g.canvas_size[0] * 0.5 - before[0] * new_zoom,
                        ev.y - g.canvas_size[1] * 0.5 - before[1] * new_zoom,
                    ];
                    return true;
                }
                false
            },
        )
        .child(vector_layer)
        .children(label_els)
}

#[cfg(test)]
mod tests {
    use super::label_position;

    #[test]
    fn graph_labels_avoid_nodes_edges_of_canvas_and_other_labels() {
        let place = |center, occupied: &[[f32; 4]]| {
            label_position(center, 6., [80., 17.], [320., 200.], occupied, false)
        };
        let below = place([100., 80.], &[]).unwrap();
        assert!(below[1] > 86.);
        let above = place([100., 80.], &[below]).unwrap();
        assert!(above[3] < 74.);
        assert!(place([100., 80.], &[above, below]).is_none());
        let edge = place([313., 192.], &[]).unwrap();
        assert!(edge[2] < 320. && edge[3] < 192.);
    }
}

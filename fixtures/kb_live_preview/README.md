# Pigcode Knowledge Base Live Preview — Cross-Language Golden Fixtures

This directory holds the **12 canonical cross-language golden JSON fixtures** shared by:

- **Desktop / Core (Rust)**: `cargo test -p pigcode-kb` (`crates/pigcode-kb/tests/golden_fixtures.rs`)
- **Mobile (Flutter / pure Dart)**: `flutter test` (`apps/mobile/app/test/kb_poc/`)

Both implementations **must pass 100% of all 12 fixtures with zero semantic drift**.

## Coordinate Convention (UTF-8 vs UTF-16)

- Every `[start, end]` range and `"utf8"` cursor offset in these JSON files is a **UTF-8 byte offset relative to the owning block's `"raw"` string** (`0 <= start <= end <= raw.utf8Bytes.length`), guaranteed to lie on valid UTF-8 character boundaries.
- Rust consumes UTF-8 byte offsets natively.
- Dart (`String` = UTF-16 code units) converts between UTF-8 byte offsets and UTF-16 code-unit indices when loading fixtures and asserting output (explicitly exercising CJK 3-byte UTF-8 and Emoji 4-byte UTF-8 / UTF-16 surrogate pairs).

## Schema (`schema_version = 1`)

```json
{
  "schema_version": 1,
  "name": "<fixture_stem>",
  "description": "<human-readable summary>",
  "markdown": "<full Markdown document including optional YAML frontmatter>",
  "expected_frontmatter": null,
  "cases": [
    {
      "id": "<case_id>",
      "mode": "live_preview | source | reading",
      "selection": {
        "anchor": { "block": 0, "utf8": 0 },
        "focus":  { "block": 0, "utf8": 0 }
      },
      "expected_blocks": [
        {
          "kind": "paragraph | heading | list_item | blockquote | callout | code_fence | mermaid_block | table | math_block | embed_block | thematic_break",
          "raw": "<exact UTF-8 source text of this block>",
          "widget_kind": "text | table | callout | embed_image | embed_note | math_block | mermaid_block | thematic_break",
          "active": true,
          "concealed": [[start, end]],
          "replacements": [{ "range": [start, end], "display": "...", "kind": "wikilink_alias | embed_image | embed_note | task_unchecked | task_checked | bullet" }],
          "spans": [{ "range": [start, end], "style": "<span_style>" }],
          "strikes": [[start, end]],
          "line_fills": [{ "range": [start, end], "kind": "quote_bar | callout_bar | code_block | math_block", "...": "..." }],
          "links": [{ "range": [start, end], "target": "...", "kind": "wikilink | embed | external | tag" }]
        }
      ]
    }
  ]
}
```

### Exact Enum Values

- **`mode`**: `"live_preview"`, `"source"`, `"reading"`
- **`kind`**: `"paragraph"`, `"heading"`, `"list_item"`, `"blockquote"`, `"callout"`, `"code_fence"`, `"mermaid_block"`, `"table"`, `"math_block"`, `"embed_block"`, `"thematic_break"`
- **`widget_kind`**: `"text"`, `"table"`, `"callout"`, `"embed_image"`, `"embed_note"`, `"math_block"`, `"mermaid_block"`, `"thematic_break"`
- **`replacements[].kind`**: `"wikilink_alias"`, `"embed_image"`, `"embed_note"`, `"task_unchecked"`, `"task_checked"`, `"bullet"`
- **`spans[].style`**:
  `"heading_1"`, `"heading_2"`, `"heading_3"`, `"heading_4"`, `"heading_5"`, `"heading_6"`,
  `"bold"`, `"italic"`, `"strikethrough"`, `"highlight"`, `"inline_code"`, `"inline_math"`,
  `"math_block"`, `"code_block"`, `"code_fence_marker"`, `"wikilink"`, `"wikilink_raw"`,
  `"embed"`, `"embed_raw"`, `"link"`, `"tag"`, `"syntax_marker"`, `"list_marker"`,
  `"task_checkbox"`, `"task_done"`, `"blockquote"`, `"callout_header"`, `"callout_title"`,
  `"table_header"`, `"table_delimiter"`
- **`line_fills[]`**:
  - `{ "range": [s, e], "kind": "quote_bar", "depth": 1 }`
  - `{ "range": [s, e], "kind": "callout_bar", "callout_type": "warning" }`
  - `{ "range": [s, e], "kind": "code_block" }`
  - `{ "range": [s, e], "kind": "math_block" }`
- **`links[].kind`**: `"wikilink"`, `"embed"`, `"external"`, `"tag"`

## Deterministic Parsing & Projection Rules (Rust ↔ Dart Parity Contract)

1. **YAML Frontmatter isolation**:
   - Recognized only at byte 0 when line 0 is `---` (optional trailing spaces/tabs) and a later line is `---` or `...`.
   - `frontmatter.raw` covers byte `0` through the end of the closing delimiter line (excluding its `\n`).
   - Only the single `\n` terminating the closing delimiter line separates frontmatter from the body; body blocks never include frontmatter lines.
2. **Block splitting**:
   - Body blocks are separated by `'\n'` (`blocks.map(b => b.raw).join('\n')` is 100% lossless).
   - Multi-line blocks (`code_fence`, `mermaid_block`, `math_block`, `table`, `blockquote`, `callout`) retain internal `'\n'` inside `raw`.
   - Single-line blocks (`heading`, `thematic_break`, `list_item`, `embed_block`, `paragraph`, including empty blank lines `raw: ""`) each occupy one line.
   - `mermaid_block`: fenced code block whose first info token equals `"mermaid"` (case-insensitive).
   - `embed_block`: line whose trimmed content is a single `![[...]]` (classified as `embed_image` for `.png/.jpg/.jpeg/.gif/.webp/.svg/.avif/.bmp/.ico`, else `embed_note`).
3. **Inline Closed-Interval Expand/Collapse Rule (`live_preview`)**:
   - An inline syntax node with full outer range `[node.start, node.end]` expands iff the active selection inside the block `[sel.start, sel.end]` intersects `[node.start, node.end]` as a **closed interval** (`sel.start <= node.end && node.start <= sel.end`).
   - Expanded nodes cancel `concealed` / `replacements`, emit `syntax_marker` on delimiters, and **preserve content styling** (bold/italic/highlight/code/math/link/wikilink) to prevent visual jump.
   - Untouched inline nodes on the same line remain collapsed.
   - In `source` mode, all nodes expand (`concealed = []`, `replacements = []`, `line_fills = []`, `widget_kind = "text"`).
   - In `reading` mode, all nodes collapse (`active = false` for marker expansion).
4. **Block-Level Reveal Rules (`live_preview`)**:
   - **Heading (`# `..`###### `)**: reveals on line activation (`active == true`).
   - **ListItem (`- `, `- [ ] `, `- [x] `)**: marker/checkbox replacement (`•` / `☐` / `☑`) cancels ONLY when selection intersects `[indent_bytes, prefix_range.end]` (keeping the checkbox rendered while typing list item text!). Checked task body text carries `task_done`.
   - **Blockquote / Callout**: per-line `> ` (or line 0 `> [!type]+ `) reveals only on the active line; `line_fills` provides `quote_bar { depth }` or `callout_bar { callout_type }`.
   - **CodeFence / MermaidBlock / MathBlock**: closed inactive blocks conceal opening/closing fences (including adjacent `\n` when body is non-empty); active or unclosed blocks stay in source editing state (`concealed = []`, `widget_kind = "text"` for Mermaid/Math).
   - **Table**: `widget_kind = "table"` in `live_preview`/`reading`, `"text"` in `source`. Escaped `\|` never splits columns; `[[target\|alias]]` inside a table cell uses `\|` as alias separator.
   - **EmbedBlock**: `widget_kind = "embed_image" | "embed_note"` when inactive, `"text"` when active/source.
5. **Normalization & Ordering**:
   - `concealed` and `replacements` are strictly non-overlapping (mutually disjoint), non-empty (`start < end`), and sorted ascending by `(start, end)`.
   - `spans` are deduplicated and sorted ascending by `(range.start, range.end, style)` using alphabetical ASCII order on the `style` string.
   - `strikes`, `line_fills`, and `links` are deduplicated and sorted ascending by `(range.start, range.end, kind, target)`.

## Fixture Index (12 Files)

1. `cjk_mixed_inline.json` — Mixed CJK/English + 4-byte Emoji + bold/italic/strike/highlight/inline code
2. `caret_enter_leave_inline.json` — 6 states around `**词**` (outside before, left boundary, inside, right boundary, outside after, cross-selection) with untouched sibling node
3. `nested_and_unclosed_marks.json` — Nested `**_粗斜_**`, backslash escape `\*字面\*`, intra-word `snake_case_id`, unclosed `**半截`
4. `wikilink_variants.json` — `[[笔记]]`, `[[目录/笔记#标题]]`, `[[笔记#^blk123]]`, `[[adr/架构决策#存储层|存储设计]]`, inline `![[图标.png]]`, standalone `![[assets/架构图.png]]` & `![[notes/设计综述#核心结论]]`
5. `headings_and_outline.json` — H1–H6 inactive vs active line `# ` conceal rules + inline bold inside H2
6. `nested_lists_and_tasks.json` — Nested unordered/ordered lists and `- [ ]` / `- [x]` task checkbox replacements (body caret vs prefix caret)
7. `blockquote_and_callout.json` — Nested blockquotes (`depth = 1, 2`) and collapsible `> [!warning]+ 标题` Callout
8. `fenced_code_and_lang.json` — Multi-language ` ``` ` & `~~~` fences and unclosed fence edit state
9. `gfm_table_cjk.json` — CJK GFM table with `[[adr/存储\|存储层]]` wikilink alias, `a\|b` escaped pipe, and inline code
10. `math_inline_and_block.json` — Inline `$E=mc^2$`, currency exclusion (`$10`..`$20`), multi-line & single-line `$$...$$` math blocks
11. `mermaid_block.json` — Mermaid fence in inactive, active, reading, and source modes
12. `frontmatter_and_tags.json` — Isolated YAML frontmatter + nested `#父标签/子标签` & `#rust-2024` (excluding URL fragments, numeric `#123`, inline code, and fenced code)

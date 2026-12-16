import 'dart:convert';
import 'dart:typed_data';

import 'package:pigcode_mobile/features/kb_poc/document_model.dart';
import 'package:pigcode_mobile/state/kb.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../helpers/fake_rpc_transport.dart';

final class FakeKbNoteRecord {
  FakeKbNoteRecord({
    required this.kbId,
    required this.relPath,
    required this.title,
    required this.rawContent,
    this.revision = 1,
    this.noteType,
    this.tags = const <String>[],
    this.properties = const <String, Object?>{},
    this.diagnostics = const <KbPropertyDiagnostic>[],
  });

  final KbId kbId;
  String relPath;
  String title;
  String rawContent;
  int revision;
  String? noteType;
  List<String> tags;
  Map<String, Object?> properties;
  List<KbPropertyDiagnostic> diagnostics;

  String get noteKey => 'nt_${relPath.hashCode.abs()}';

  KbNoteSummary toSummary({int backlinks = 0, int outlinks = 0}) {
    final slash = relPath.lastIndexOf('/');
    final folder = slash >= 0 ? relPath.substring(0, slash) : '';
    return KbNoteSummary(
      contentSha256: kbSha256Utf8(rawContent),
      backlinkCount: backlinks,
      byteSize: utf8.encode(rawContent).length,
      createdAt: '2026-12-07T09:00:00Z',
      folder: folder,
      hasFrontmatter: rawContent.startsWith('---\n'),
      noteId: noteKey,
      noteKey: noteKey,
      noteType: noteType,
      outlinkCount: outlinks,
      relPath: relPath,
      revision: revision,
      tags: tags,
      title: title,
      updatedAt: '2026-12-07T12:00:00Z',
      wordCount: rawContent.split(RegExp(r'\s+')).length,
    );
  }

  KbNoteDetail toDetail({int backlinks = 0, int outlinks = 0}) {
    var body = rawContent;
    if (body.startsWith('---\n')) {
      final closeIdx = body.indexOf('\n---\n', 4);
      if (closeIdx >= 0) {
        body = body.substring(closeIdx + 5);
      }
    }
    return KbNoteDetail(
      body: body,
      contentSha256: kbSha256Utf8(rawContent),
      diagnostics: diagnostics,
      properties: properties,
      rawContent: rawContent,
      summary: toSummary(backlinks: backlinks, outlinks: outlinks),
    );
  }
}

final class FakeKbSnapshotRecord {
  FakeKbSnapshotRecord({required this.summary, required this.content});

  final KbSnapshotSummary summary;
  final String content;
}

/// Full in-memory fake Pigcode Host KB JSON-RPC responder attached to
/// [FakeRpcTransport], faithfully enforcing optimistic concurrency, 32 KiB
/// chunked asset transfers, `ifNoneMatchSha256`, soft trash, and notifications.
final class FakeKbHostServer {
  FakeKbHostServer({required this.hostId}) {
    _seedDefaultFixtures();
  }

  final HostId hostId;
  final List<String> invokedMethods = <String>[];
  final List<KbAssetUploadChunkParams> uploadChunks =
      <KbAssetUploadChunkParams>[];
  final List<KbAssetReadChunkParams> readChunks = <KbAssetReadChunkParams>[];
  Map<String, Object?>? lastNoteCreateParams;
  KbViewUpsertParams? lastViewUpsert;
  Map<String, Object?>? lastNoteUpdateParams;
  bool emitOwnEchoOnUpdate = false;
  String? failAssetUploadMessage;

  final captureReceipts = <(KbId, String), String>{};
  bool loseCaptureReply = false;
  final List<KbSummary> kbs = <KbSummary>[];
  final Map<KbId, Map<String, FakeKbNoteRecord>> notesByKb =
      <KbId, Map<String, FakeKbNoteRecord>>{};
  final Map<KbId, List<KbNoteType>> typesByKb = <KbId, List<KbNoteType>>{};
  final Map<KbId, List<KbDataView>> viewsByKb = <KbId, List<KbDataView>>{};
  final Map<KbId, List<KbTemplateSummary>> templatesByKb =
      <KbId, List<KbTemplateSummary>>{};
  final Map<KbId, Map<String, String>> templateBodiesByKb =
      <KbId, Map<String, String>>{};
  final Map<KbId, List<KbBookmarkItem>> bookmarksByKb =
      <KbId, List<KbBookmarkItem>>{};
  final Map<KbId, List<KbTrashItem>> trashByKb = <KbId, List<KbTrashItem>>{};
  final Map<KbId, Map<String, FakeKbNoteRecord>> trashPayloadsByKb =
      <KbId, Map<String, FakeKbNoteRecord>>{};
  final Map<KbId, Map<String, List<FakeKbSnapshotRecord>>> historyByKb =
      <KbId, Map<String, List<FakeKbSnapshotRecord>>>{};
  final Map<KbId, Map<String, Uint8List>> assetsByKb =
      <KbId, Map<String, Uint8List>>{};
  final Map<String, BytesBuilder> _stagedUploads = <String, BytesBuilder>{};
  final Set<KbId> subscribedKbIds = <KbId>{};
  int _nextTrashSeq = 1;
  int _nextSnapSeq = 1;

  void _seedDefaultFixtures() {
    kbs.addAll(<KbSummary>[
      KbSummary(
        createdAt: '2026-12-01T10:00:00Z',
        defaultAgentPolicy: KbAgentPolicy.approvalWrite,
        description: '架构决策与工程复盘',
        globalEnabled: true,
        hasMetaLayer: true,
        hostId: hostId,
        id: 'kb_arch',
        inboxDir: '归档/收件箱',
        name: '工程架构知识库',
        noteCount: 2,
        // Intentionally inject a secret host rootPath to verify Mobile redacts & never renders it!
        rootPath: '/Users/secret/private-kb-root',
        trashRetentionDays: 30,
        updatedAt: '2026-12-07T10:00:00Z',
      ),
      KbSummary(
        createdAt: '2026-12-02T10:00:00Z',
        defaultAgentPolicy: KbAgentPolicy.readOnly,
        description: '产品文档库',
        globalEnabled: false,
        hasMetaLayer: false,
        hostId: hostId,
        id: 'kb_docs',
        name: '产品规格库',
        noteCount: 1,
        rootPath: '/Users/secret/private-docs-root',
        trashRetentionDays: 30,
        updatedAt: '2026-12-07T10:00:00Z',
      ),
    ]);

    typesByKb['kb_arch'] = <KbNoteType>[
      const KbNoteType(
        name: '架构决策 (ADR)',
        schemaVersion: 1,
        slug: 'adr',
        fields: <KbFieldDef>[
          KbFieldDef(
            key: 'status',
            kind: KbFieldKind.select,
            label: '状态',
            required: true,
            defaultValue: 'accepted',
            options: <KbSelectOption>[
              KbSelectOption(label: '提议中', value: 'proposed'),
              KbSelectOption(label: '已采纳', value: 'accepted'),
              KbSelectOption(label: '已废弃', value: 'deprecated'),
            ],
          ),
          KbFieldDef(key: 'owner', kind: KbFieldKind.text, label: '负责人'),
          KbFieldDef(
            key: 'reviewed_at',
            kind: KbFieldKind.datetime,
            label: '评审时间',
          ),
        ],
      ),
    ];

    final archDecision = FakeKbNoteRecord(
      kbId: 'kb_arch',
      relPath: 'engineering/架构决策.md',
      title: '架构决策',
      noteType: 'adr',
      tags: const <String>['architecture/kb', 'storage'],
      properties: const <String, Object?>{
        'title': '架构决策',
        'status': 'invalid_option',
        'tags': <String>['architecture/kb', 'storage'],
      },
      diagnostics: const <KbPropertyDiagnostic>[
        KbPropertyDiagnostic(
          fieldKey: 'status',
          kind: KbDiagnosticKind.unknownOption,
          message: "Field 'status' has unknown option 'invalid_option'",
          rawValue: 'invalid_option',
          suggestedFix: 'Choose one of: proposed, accepted, deprecated',
        ),
      ],
      rawContent: '''---
title: 架构决策
type: adr
status: invalid_option
tags:
  - architecture/kb
  - storage
---
# 架构决策

参考 [[engineering/存储设计|存储设计]] 并确认以下任务：

- [ ] 完成 32 KiB 资源分块传输
- [x] 验证纯 Dart 行内实时预览

## 存储选型

分库 WAL SQLite 物理隔离。

## 客户端边界

手机端保持纯 Dart 零 FFI。''',
    );

    final storageDesign = FakeKbNoteRecord(
      kbId: 'kb_arch',
      relPath: 'engineering/存储设计.md',
      title: '存储设计',
      tags: const <String>['storage'],
      properties: const <String, Object?>{
        'title': '存储设计',
        'tags': <String>['storage'],
      },
      rawContent: '''# 存储设计

本文被 [[engineering/架构决策]] 引用。

![[assets/arch-diagram.png]]''',
    );

    notesByKb['kb_arch'] = <String, FakeKbNoteRecord>{
      archDecision.relPath: archDecision,
      storageDesign.relPath: storageDesign,
    };

    notesByKb['kb_docs'] = <String, FakeKbNoteRecord>{
      'overview.md': FakeKbNoteRecord(
        kbId: 'kb_docs',
        relPath: 'overview.md',
        title: '产品总览',
        rawContent: '# 产品总览\n\n第二个知识库的内容。',
      ),
    };

    bookmarksByKb['kb_arch'] = const <KbBookmarkItem>[
      KbBookmarkItem(
        kind: 'note',
        target: 'engineering/架构决策.md',
        title: '架构决策',
      ),
    ];

    historyByKb['kb_arch'] = <String, List<FakeKbSnapshotRecord>>{
      'engineering/架构决策.md': <FakeKbSnapshotRecord>[
        FakeKbSnapshotRecord(
          summary: KbSnapshotSummary(
            actor: 'user_desktop',
            byteSize: 120,
            createdAt: '2026-12-07T08:30:00Z',
            id: 'snap_init_1',
            noteKey: archDecision.noteKey,
            reason: KbSnapshotReason.manual,
            relPath: 'engineering/架构决策.md',
            revision: 0,
          ),
          content: '# 架构决策（初始草案）\n\n早期设计备忘。',
        ),
      ],
    };

    assetsByKb['kb_arch'] = <String, Uint8List>{
      'assets/arch-diagram.png': validTestPngBytes,
    };

    viewsByKb['kb_arch'] = <KbDataView>[
      const KbDataView(
        slug: 'adr-board',
        name: 'ADR 决策视图',
        schemaVersion: 1,
        layout: KbViewLayout.table,
        source: KbViewSource(noteTypes: <String>['adr']),
        columns: <String>['status', 'owner'],
        groupBy: 'status',
      ),
    ];

    templatesByKb['kb_arch'] = const <KbTemplateSummary>[
      KbTemplateSummary(
        slug: 'adr-template',
        name: 'ADR 决策模板',
        noteType: 'adr',
        relPath: '.pigcode-kb/templates/adr-template.md',
        variables: <String>['title', 'owner'],
      ),
    ];
    templateBodiesByKb['kb_arch'] = <String, String>{
      'adr-template':
          '---\ntype: adr\nstatus: proposed\nowner: {{owner}}\n---\n## 背景\n\n{{title}} 的背景说明。\n',
    };
  }

  /// Wires this fake host server onto [transport].
  void attach(FakeRpcTransport transport) {
    transport.onRequest = handleRequest;
  }

  void handleRequest(RpcRequest req, FakeRpcTransport t) {
    invokedMethods.add(req.method);
    final params = req.params is Map<String, Object?>
        ? req.params! as Map<String, Object?>
        : const <String, Object?>{};

    switch (req.method) {
      case RpcMethods.hostStatus:
        t.respondSuccess(
          req.id,
          HostStatusResult(
            hostId: hostId,
            hostName: '测试开发主机',
            protocolVersion: 1,
            runtime: 'pigcode-host',
            activeRuns: 0,
            pendingRequests: 0,
          ).toJson(),
        );
      case RpcMethods.projectList:
        t.respondSuccess(
          req.id,
          const ProjectListResult(projects: <ProjectSummary>[]).toJson(),
        );
      case RpcMethods.threadList:
        t.respondSuccess(
          req.id,
          const ThreadListResult(threads: <ThreadSummary>[]).toJson(),
        );
      case RpcMethods.threadDraftOptions:
        t.respondSuccess(
          req.id,
          const ThreadDraftOptionsResult(
            instances: <AgentInstanceOption>[],
          ).toJson(),
        );
      case RpcMethods.kbList:
        t.respondSuccess(
          req.id,
          KbListResult(kbs: kbs, supportsTurnRefs: true).toJson(),
        );
      case RpcMethods.kbSubscribe:
        final p = KbSubscribeParams.fromJson(params);
        subscribedKbIds.add(p.kbId);
        t.respondSuccess(
          req.id,
          KbSubscribeResult(kbId: p.kbId, subscribed: true).toJson(),
        );
      case RpcMethods.kbUnsubscribe:
        final p = KbUnsubscribeParams.fromJson(params);
        subscribedKbIds.remove(p.kbId);
        t.respondSuccess(
          req.id,
          KbUnsubscribeResult(kbId: p.kbId, unsubscribed: true).toJson(),
        );
      case RpcMethods.kbTree:
        final p = KbTreeParams.fromJson(params);
        final notes = notesByKb[p.kbId] ?? const <String, FakeKbNoteRecord>{};
        final assets = assetsByKb[p.kbId] ?? const <String, Uint8List>{};
        t.respondSuccess(
          req.id,
          KbTreeResult(
            kbId: p.kbId,
            root: _buildTree(
              notes,
              assets,
              includeAssets: p.includeAssets ?? false,
            ),
            totalNotes: notes.length,
          ).toJson(),
        );
      case RpcMethods.kbTypeList:
        final p = KbTypeListParams.fromJson(params);
        t.respondSuccess(
          req.id,
          KbTypeListResult(
            kbId: p.kbId,
            types: typesByKb[p.kbId] ?? const <KbNoteType>[],
          ).toJson(),
        );
      case RpcMethods.kbTypeUpsert:
        final p = KbTypeUpsertParams.fromJson(params);
        final list = typesByKb.putIfAbsent(p.kbId, () => <KbNoteType>[]);
        list.removeWhere((item) => item.slug == p.noteType.slug);
        list.add(p.noteType);
        t.respondSuccess(
          req.id,
          KbTypeUpsertResult(kbId: p.kbId, noteType: p.noteType).toJson(),
        );
      case RpcMethods.kbTypeDelete:
        final p = KbTypeDeleteParams.fromJson(params);
        final list = typesByKb[p.kbId];
        final before = list?.length ?? 0;
        list?.removeWhere((item) => item.slug == p.slug);
        t.respondSuccess(
          req.id,
          KbTypeDeleteResult(
            deleted: (list?.length ?? 0) < before,
            slug: p.slug,
          ).toJson(),
        );
      case RpcMethods.kbViewList:
        final p = KbViewListParams.fromJson(params);
        t.respondSuccess(
          req.id,
          KbViewListResult(
            kbId: p.kbId,
            views: viewsByKb[p.kbId] ?? const <KbDataView>[],
          ).toJson(),
        );
      case RpcMethods.kbViewUpsert:
        final p = KbViewUpsertParams.fromJson(params);
        lastViewUpsert = p;
        final list = viewsByKb.putIfAbsent(p.kbId, () => <KbDataView>[]);
        list.removeWhere((item) => item.slug == p.view.slug);
        list.add(p.view);
        t.respondSuccess(
          req.id,
          KbViewUpsertResult(kbId: p.kbId, view: p.view).toJson(),
        );
      case RpcMethods.kbViewDelete:
        final p = KbViewDeleteParams.fromJson(params);
        final list = viewsByKb[p.kbId];
        final before = list?.length ?? 0;
        list?.removeWhere((item) => item.slug == p.slug);
        t.respondSuccess(
          req.id,
          KbViewDeleteResult(
            deleted: (list?.length ?? 0) < before,
            slug: p.slug,
          ).toJson(),
        );
      case RpcMethods.kbBoardPage:
        // This fixture represents an older host. Board-specific tests provide
        // their own incremental responses.
        t.respondFailure(
          req.id,
          code: ErrorCode.methodNotFound,
          message: 'unsupported',
        );
      case RpcMethods.kbViewQuery:
        final p = KbViewQueryParams.fromJson(params);
        final viewDef =
            p.inlineView ??
            viewsByKb[p.kbId]?.where((v) => v.slug == p.slug).firstOrNull;
        final notes =
            notesByKb[p.kbId]?.values.toList() ?? <FakeKbNoteRecord>[];
        final filtered = notes.where((n) {
          if (viewDef == null) return true;
          if (viewDef.source.noteTypes.isNotEmpty &&
              !viewDef.source.noteTypes.contains(n.noteType)) {
            return false;
          }
          final fp = viewDef.source.folderPrefix;
          if (fp != null && fp.isNotEmpty && !n.relPath.startsWith('$fp/')) {
            return false;
          }
          if (viewDef.source.tags.isNotEmpty &&
              !viewDef.source.tags.any((tag) => n.tags.contains(tag))) {
            return false;
          }
          return true;
        }).toList();
        final rows = filtered
            .map(
              (n) => KbViewRow(
                note: n.toSummary(),
                values: Map<String, Object?>.of(n.properties),
                diagnostics: n.diagnostics,
              ),
            )
            .toList(growable: false);
        final groups = <KbViewGroup>[];
        final groupBy = viewDef?.groupBy;
        if (groupBy != null && groupBy.isNotEmpty) {
          final byKey = <String?, List<KbViewRow>>{};
          for (final row in rows) {
            final map = row.values is Map<String, Object?>
                ? row.values! as Map<String, Object?>
                : const <String, Object?>{};
            final raw = groupBy == r'$folder'
                ? row.note.folder
                : map[groupBy]?.toString();
            final key = (raw == null || raw.isEmpty) ? null : raw;
            byKey.putIfAbsent(key, () => <KbViewRow>[]).add(row);
          }
          for (final entry in byKey.entries) {
            groups.add(
              KbViewGroup(
                key: entry.key,
                label: entry.key ?? '未分类',
                rows: entry.value,
                totalCount: entry.value.length,
              ),
            );
          }
        }
        t.respondSuccess(
          req.id,
          KbViewQueryResult(
            columns: viewDef?.columns ?? const <String>[],
            rows: rows,
            groups: groups,
            totalCount: rows.length,
            view: viewDef,
          ).toJson(),
        );
      case RpcMethods.kbGraphLocal:
        final p = KbGraphLocalParams.fromJson(params);
        final kbNotes = notesByKb[p.kbId] ?? const <String, FakeKbNoteRecord>{};
        final graphNodes = <KbGraphNode>[
          for (final n in kbNotes.values)
            KbGraphNode(
              id: n.noteKey,
              label: kbFilenameStem(n.relPath),
              relPath: n.relPath,
              noteKey: n.noteKey,
              noteType: n.noteType,
              folder: kbParentFolder(n.relPath),
              tags: n.tags,
              degree: 1,
              isGhost: false,
            ),
          if (p.includeGhosts ?? true)
            const KbGraphNode(
              id: 'ghost:未来路线图',
              label: '未来路线图',
              relPath: '未来路线图.md',
              degree: 1,
              isGhost: true,
            ),
        ];
        final center =
            kbNotes[p.relPath]?.noteKey ??
            (graphNodes.isNotEmpty ? graphNodes.first.id : null);
        final graphEdges = <KbGraphEdge>[
          if (graphNodes.length >= 2)
            KbGraphEdge(
              source: graphNodes[0].id,
              target: graphNodes[1].id,
              kind: KbLinkKind.wikilink,
              weight: 1,
            ),
        ];
        t.respondSuccess(
          req.id,
          KbGraphResult(
            kbId: p.kbId,
            centerNodeId: center,
            nodes: graphNodes,
            edges: graphEdges,
          ).toJson(),
        );
      case RpcMethods.kbGraphGlobal:
        final p = KbGraphGlobalParams.fromJson(params);
        final kbNotes = notesByKb[p.kbId] ?? const <String, FakeKbNoteRecord>{};
        final filtered = kbNotes.values.where((n) {
          if (p.noteTypes.isNotEmpty && !p.noteTypes.contains(n.noteType)) {
            return false;
          }
          if (p.tags.isNotEmpty && !p.tags.any((tag) => n.tags.contains(tag))) {
            return false;
          }
          if (p.folderPrefix != null &&
              p.folderPrefix!.isNotEmpty &&
              !n.relPath.startsWith('${p.folderPrefix}/')) {
            return false;
          }
          return true;
        }).toList();
        final graphNodes = <KbGraphNode>[
          for (final n in filtered)
            KbGraphNode(
              id: n.noteKey,
              label: kbFilenameStem(n.relPath),
              relPath: n.relPath,
              noteKey: n.noteKey,
              noteType: n.noteType,
              folder: kbParentFolder(n.relPath),
              tags: n.tags,
              degree: 2,
              isGhost: false,
            ),
          if (p.includeGhosts ?? true)
            const KbGraphNode(
              id: 'ghost:待建文档',
              label: '待建文档',
              relPath: '待建文档.md',
              degree: 1,
              isGhost: true,
            ),
        ];
        final graphEdges = <KbGraphEdge>[
          if (graphNodes.length >= 2)
            KbGraphEdge(
              source: graphNodes[0].id,
              target: graphNodes[1].id,
              kind: KbLinkKind.wikilink,
              weight: 1,
            ),
        ];
        t.respondSuccess(
          req.id,
          KbGraphResult(
            kbId: p.kbId,
            nodes: graphNodes,
            edges: graphEdges,
          ).toJson(),
        );
      case RpcMethods.kbTemplateList:
        final p = KbTemplateListParams.fromJson(params);
        t.respondSuccess(
          req.id,
          KbTemplateListResult(
            kbId: p.kbId,
            templates: templatesByKb[p.kbId] ?? const <KbTemplateSummary>[],
          ).toJson(),
        );
      case RpcMethods.kbTemplateApply:
        final p = KbTemplateApplyParams.fromJson(params);
        final rawBody =
            templateBodiesByKb[p.kbId]?[p.slug] ?? '# {{title}}\n\n模板正文内容。';
        var rendered = rawBody.replaceAll(
          '{{title}}',
          p.title ?? kbFilenameStem(p.targetRelPath),
        );
        if (p.variables is Map) {
          for (final entry in (p.variables! as Map).entries) {
            rendered = rendered.replaceAll(
              '{{${entry.key}}}',
              entry.value.toString(),
            );
          }
        }
        KbNoteDetail? createdDetail;
        if (p.createNote ?? true) {
          final kbNotes = notesByKb.putIfAbsent(
            p.kbId,
            () => <String, FakeKbNoteRecord>{},
          );
          final rec = FakeKbNoteRecord(
            kbId: p.kbId,
            relPath: p.targetRelPath,
            title: kbFilenameStem(p.targetRelPath),
            rawContent: rendered,
            revision: 1,
          );
          kbNotes[p.targetRelPath] = rec;
          createdDetail = rec.toDetail();
        }
        t.respondSuccess(
          req.id,
          KbTemplateApplyResult(
            relPath: p.targetRelPath,
            renderedContent: rendered,
            note: createdDetail,
          ).toJson(),
        );
      case RpcMethods.kbDistillPreview:
        final p = KbDistillPreviewParams.fromJson(params);
        final title = p.title?.trim().isNotEmpty == true
            ? p.title!.trim()
            : '会话沉淀结论';
        t.respondSuccess(
          req.id,
          KbDistillPreviewResult(
            draft: KbDistillDraft(
              kbId: p.kbId,
              suggestedRelPath: 'inbox/$title.md',
              title: title,
              noteType: p.noteType,
              tags: const <String>['distilled'],
              properties: const <String, Object?>{},
              body: '# $title\n\n## Key Findings\n\n来自会话 ${p.threadId} 的结构化沉淀。',
              source: KbNoteSource(
                hostId: hostId,
                projectId: 'proj_1',
                threadId: p.threadId,
                runId: p.runId,
              ),
            ),
          ).toJson(),
        );
      case RpcMethods.kbDistillCommit:
        final p = KbDistillCommitParams.fromJson(params);
        final kbNotes = notesByKb.putIfAbsent(
          p.kbId,
          () => <String, FakeKbNoteRecord>{},
        );
        final rec = FakeKbNoteRecord(
          kbId: p.kbId,
          relPath: p.relPath,
          title: kbFilenameStem(p.relPath),
          noteType: p.noteType,
          tags: p.tags,
          properties: <String, Object?>{'source': p.source.toJson()},
          rawContent: p.body,
          revision: 1,
        );
        kbNotes[p.relPath] = rec;
        t.respondSuccess(
          req.id,
          KbDistillCommitResult(note: rec.toDetail()).toJson(),
        );
      case RpcMethods.kbTaskList:
        final p = KbTaskListParams.fromJson(params);
        final all = <KbTaskItem>[];
        final words = p.query ?? '';
        final notes = notesByKb[p.kbId]?.values.toList() ?? [];
        notes.sort((a, b) => a.relPath.compareTo(b.relPath));
        for (final n in notes) {
          final blocks = DocumentBuffer.fromMarkdown(n.rawContent).blocks;
          for (final (i, b) in blocks.indexed) {
            if (!b.isTaskItem) {
              continue;
            }
            final label = b.source
                .substring(b.metadata.taskBracketEndUtf16)
                .trim();
            if (!kbTaskMatches(words, n.relPath, label)) {
              continue;
            }
            final parsed = kbReadTaskDate(label);
            all.add(
              KbTaskItem(
                blockIndex: i,
                checked: b.metadata.taskChecked!,
                contentSha256: kbSha256Utf8(n.rawContent),
                label: parsed.label,
                dueDate: parsed.dueDate,
                line: i + 1,
                relPath: n.relPath,
                revision: n.revision,
              ),
            );
          }
        }
        final offset = p.offset ?? 0;
        final limit = p.limit ?? 40;
        t.respondSuccess(
          req.id,
          kbTaskPage(
            items: all,
            kbId: p.kbId,
            offset: offset,
            limit: limit,
            today: p.today ?? '2026-12-07',
            due: p.due,
            checked: p.checked,
          ).toJson(),
        );
      case RpcMethods.kbTaskSetDue:
      case RpcMethods.kbTaskSetChecked:
        final deadline = req.method == RpcMethods.kbTaskSetDue
            ? KbTaskSetDueParams.fromJson(params)
            : null;
        final p = deadline?.target ?? KbTaskSetCheckedParams.fromJson(params);
        final n = notesByKb[p.kbId]?[p.relPath];
        if (n == null ||
            n.revision != p.baseRevision ||
            kbSha256Utf8(n.rawContent) != p.expectedSha256) {
          t.respondFailure(
            req.id,
            code: ErrorCode.conflict,
            message: 'stale checkbox',
          );
          return;
        }
        final doc = DocumentBuffer.fromMarkdown(n.rawContent);
        final b = doc.blocks[p.blockIndex];
        if (deadline != null) {
          n.rawContent = doc.blocks
              .map(
                (block) =>
                    (block.id == b.id
                        ? kbWithTaskDate(block.source, deadline.dueDate)
                        : block.source) +
                    block.separatorAfter,
              )
              .join();
        } else {
          if (b.metadata.taskChecked != p.checked) {
            doc.toggleTaskCheckbox(b.id);
          }
          n.rawContent = doc.toMarkdown();
        }
        n.revision += 1;
        t.respondSuccess(
          req.id,
          KbTaskSetCheckedResult(
            revision: n.revision,
            contentSha256: kbSha256Utf8(n.rawContent),
          ).toJson(),
        );
      case RpcMethods.kbBookmarksList:
        final p = KbBookmarksListParams.fromJson(params);
        t.respondSuccess(
          req.id,
          KbBookmarksListResult(
            kbId: p.kbId,
            items: bookmarksByKb[p.kbId] ?? const <KbBookmarkItem>[],
          ).toJson(),
        );
      case RpcMethods.kbBookmarksSet:
        final p = KbBookmarksSetParams.fromJson(params);
        bookmarksByKb[p.kbId] = List<KbBookmarkItem>.of(p.items);
        t.respondSuccess(
          req.id,
          KbBookmarksSetResult(kbId: p.kbId, items: p.items).toJson(),
        );
      case RpcMethods.kbTrashList:
        final p = KbTrashListParams.fromJson(params);
        t.respondSuccess(
          req.id,
          KbTrashListResult(
            kbId: p.kbId,
            items: trashByKb[p.kbId] ?? const <KbTrashItem>[],
          ).toJson(),
        );
      case RpcMethods.kbTrashPurge:
        final p = KbTrashPurgeParams.fromJson(params);
        final list = trashByKb.putIfAbsent(p.kbId, () => <KbTrashItem>[]);
        int purged;
        if (p.trashId != null) {
          final before = list.length;
          list.removeWhere((item) => item.id == p.trashId);
          trashPayloadsByKb[p.kbId]?.remove(p.trashId);
          purged = before - list.length;
        } else {
          purged = list.length;
          list.clear();
          trashPayloadsByKb[p.kbId]?.clear();
        }
        t.respondSuccess(
          req.id,
          KbTrashPurgeResult(purgedCount: purged).toJson(),
        );
      case RpcMethods.kbNoteRead:
        final p = KbNoteReadParams.fromJson(params);
        final note = notesByKb[p.kbId]?[p.relPath];
        if (note == null) {
          t.respondFailure(
            req.id,
            code: ErrorCode.notFound,
            message: 'note not found: ${p.relPath}',
          );
          return;
        }
        t.respondSuccess(
          req.id,
          KbNoteReadResult(note: note.toDetail()).toJson(),
        );
      case RpcMethods.kbCapture:
        final p = KbCaptureParams.fromJson(params);
        final key = (p.kbId, p.captureId);
        var path = captureReceipts[key];
        if (path == null && p.stem != null && p.body != null) {
          final notes = notesByKb.putIfAbsent(p.kbId, () => {});
          final dir = kbs.firstWhere((k) => k.id == p.kbId).inboxDir ?? 'inbox';
          final prefix = dir.isEmpty ? '' : '$dir/';
          final stem = p.stem!;
          var fresh = '$prefix$stem.md';
          for (var i = 2; notes.containsKey(fresh); i++) {
            fresh = '$prefix$stem $i.md';
          }
          path = fresh;
          notes[path] = FakeKbNoteRecord(
            kbId: p.kbId,
            relPath: path,
            title: kbFilenameStem(path),
            rawContent: p.body!,
          );
          captureReceipts[key] = path;
          if (loseCaptureReply) {
            loseCaptureReply = false;
            t.respondFailure(
              req.id,
              code: ErrorCode.conflict,
              message: 'ack lost',
            );
            return;
          }
        }
        t.respondSuccess(req.id, KbCaptureResult(relPath: path).toJson());
      case RpcMethods.kbNoteCreate:
        lastNoteCreateParams = Map<String, Object?>.of(params);
        final p = KbNoteCreateParams.fromJson(params);
        final kbNotes = notesByKb.putIfAbsent(
          p.kbId,
          () => <String, FakeKbNoteRecord>{},
        );
        if (kbNotes.containsKey(p.relPath)) {
          t.respondFailure(
            req.id,
            code: ErrorCode.conflict,
            message: 'note already exists: ${p.relPath}',
          );
          return;
        }
        final created = FakeKbNoteRecord(
          kbId: p.kbId,
          relPath: p.relPath,
          title: kbFilenameStem(p.relPath),
          rawContent: p.body,
          noteType: p.noteType,
          tags: p.tags,
          properties: p.properties is Map<String, Object?>
              ? Map<String, Object?>.of(p.properties! as Map<String, Object?>)
              : <String, Object?>{},
        );
        kbNotes[p.relPath] = created;
        t.respondSuccess(
          req.id,
          KbNoteCreateResult(note: created.toDetail()).toJson(),
        );
      case RpcMethods.kbNoteUpdate:
        final p = KbNoteUpdateParams.fromJson(params);
        final note = notesByKb[p.kbId]?[p.relPath];
        if (note == null) {
          t.respondFailure(
            req.id,
            code: ErrorCode.notFound,
            message: 'note not found: ${p.relPath}',
          );
          return;
        }
        if (p.baseRevision != note.revision) {
          t.respondFailure(
            req.id,
            code: ErrorCode.conflict,
            message:
                'optimistic concurrency conflict: expected r${p.baseRevision}, current r${note.revision}',
            details: KbConflictDetail(
              kbId: p.kbId,
              noteKey: note.noteKey,
              relPath: note.relPath,
              expectedRevision: p.baseRevision,
              currentRevision: note.revision,
              remoteNote: note.toDetail(),
            ).toJson(),
          );
          return;
        }
        // Record pre-write snapshot.
        final snapId = 'snap_${_nextSnapSeq++}';
        historyByKb
            .putIfAbsent(p.kbId, () => <String, List<FakeKbSnapshotRecord>>{})
            .putIfAbsent(p.relPath, () => <FakeKbSnapshotRecord>[])
            .insert(
              0,
              FakeKbSnapshotRecord(
                summary: KbSnapshotSummary(
                  actor: 'user_mobile',
                  byteSize: utf8.encode(note.rawContent).length,
                  createdAt: '2026-12-07T12:30:00Z',
                  id: snapId,
                  noteKey: note.noteKey,
                  reason: p.snapshotReason ?? KbSnapshotReason.periodic,
                  relPath: note.relPath,
                  revision: note.revision,
                ),
                content: note.rawContent,
              ),
            );
        lastNoteUpdateParams = Map<String, Object?>.of(params);
        if (p.rawContent != null) {
          note.rawContent = p.rawContent!;
        } else if (p.body != null) {
          note.rawContent = p.body!;
        }
        if (p.properties is Map<String, Object?>) {
          final patch = p.properties! as Map<String, Object?>;
          final nextProps = Map<String, Object?>.of(note.properties);
          for (final entry in patch.entries) {
            if (entry.value == null) {
              nextProps.remove(entry.key);
              if (entry.key == 'type') {
                note.noteType = null;
              }
            } else {
              nextProps[entry.key] = entry.value;
              if (entry.key == 'type' && entry.value is String) {
                note.noteType = entry.value! as String;
              }
            }
          }
          note.properties = nextProps;
          const validStatuses = <String>{'proposed', 'accepted', 'deprecated'};
          if (validStatuses.contains(nextProps['status'])) {
            note.diagnostics = note.diagnostics
                .where((d) => d.fieldKey != 'status')
                .toList(growable: false);
          }
        }
        if (p.noteType != null) {
          note.noteType = p.noteType;
          note.properties = <String, Object?>{
            ...note.properties,
            'type': p.noteType,
          };
        }
        note.revision += 1;
        if (emitOwnEchoOnUpdate && subscribedKbIds.contains(p.kbId)) {
          t.deliverNotification(
            RpcNotifications.kbNoteChanged,
            KbNoteChangedParams(
              actor: 'user_mobile',
              kbId: p.kbId,
              kind: KbNoteChangeKind.updated,
              noteKey: note.noteKey,
              relPath: note.relPath,
              revision: note.revision,
            ).toJson(),
          );
        }
        t.respondSuccess(
          req.id,
          KbNoteUpdateResult(
            note: note.toDetail(),
            snapshotId: snapId,
          ).toJson(),
        );
      case RpcMethods.kbNoteRename:
        final p = KbNoteRenameParams.fromJson(params);
        final kbNotes = notesByKb[p.kbId];
        final note = kbNotes?.remove(p.fromRelPath);
        if (note == null) {
          t.respondFailure(
            req.id,
            code: ErrorCode.notFound,
            message: 'note not found: ${p.fromRelPath}',
          );
          return;
        }
        final oldStem = p.fromRelPath.replaceAll('.md', '');
        final newStem = p.toRelPath.replaceAll('.md', '');
        note.relPath = p.toRelPath;
        note.title = newStem.split('/').last;
        note.revision += 1;
        kbNotes![p.toRelPath] = note;
        bookmarksByKb[p.kbId] = [
          for (final item in bookmarksByKb[p.kbId] ?? const <KbBookmarkItem>[])
            if (item.kind == 'note' && item.target == p.fromRelPath)
              KbBookmarkItem(
                kind: item.kind,
                target: p.toRelPath,
                title: item.title,
                group: item.group,
              )
            else
              item,
        ];
        var updatedBacklinks = 0;
        final affected = <String>[];
        if (p.updateLinks ?? true) {
          for (final other in kbNotes.values) {
            if (other.relPath != note.relPath &&
                other.rawContent.contains(oldStem)) {
              other.rawContent = other.rawContent.replaceAll(oldStem, newStem);
              other.revision += 1;
              updatedBacklinks += 1;
              affected.add(other.relPath);
            }
          }
        }
        t.respondSuccess(
          req.id,
          KbNoteRenameResult(
            affectedPaths: affected,
            batchGroupId: 'bg_rename_1',
            note: note.toDetail(),
            updatedBacklinks: updatedBacklinks,
          ).toJson(),
        );
      case RpcMethods.kbNoteDelete:
        final p = KbNoteDeleteParams.fromJson(params);
        final note = notesByKb[p.kbId]?.remove(p.relPath);
        if (note == null) {
          t.respondFailure(
            req.id,
            code: ErrorCode.notFound,
            message: 'note not found: ${p.relPath}',
          );
          return;
        }
        final trashId = 'tr_${_nextTrashSeq++}';
        final trashItem = KbTrashItem(
          byteSize: utf8.encode(note.rawContent).length,
          deletedAt: '2026-12-07T13:00:00Z',
          deletedBy: 'user_mobile',
          expiresAt: '2027-01-06T13:00:00Z',
          id: trashId,
          itemKind: KbTrashItemKind.note,
          noteId: note.noteKey,
          originalPath: note.relPath,
          title: note.title,
        );
        trashByKb.putIfAbsent(p.kbId, () => <KbTrashItem>[]).add(trashItem);
        trashPayloadsByKb.putIfAbsent(
          p.kbId,
          () => <String, FakeKbNoteRecord>{},
        )[trashId] = note;
        t.respondSuccess(
          req.id,
          KbNoteDeleteResult(deleted: true, trashItem: trashItem).toJson(),
        );
      case RpcMethods.kbNoteRestore:
        final p = KbNoteRestoreParams.fromJson(params);
        final restored = trashPayloadsByKb[p.kbId]?.remove(p.trashId);
        trashByKb[p.kbId]?.removeWhere((item) => item.id == p.trashId);
        if (restored == null) {
          t.respondFailure(
            req.id,
            code: ErrorCode.notFound,
            message: 'trash item not found: ${p.trashId}',
          );
          return;
        }
        final targetPath = p.targetRelPath ?? restored.relPath;
        restored.relPath = targetPath;
        notesByKb.putIfAbsent(
          p.kbId,
          () => <String, FakeKbNoteRecord>{},
        )[targetPath] = restored;
        t.respondSuccess(
          req.id,
          KbNoteRestoreResult(
            note: restored.toDetail(),
            relPath: targetPath,
            restored: true,
          ).toJson(),
        );
      case RpcMethods.kbDailyOpen:
        final p = KbDailyOpenParams.fromJson(params);
        final date = p.date ?? '2026-12-07';
        final relPath = 'daily/$date.md';
        final kbNotes = notesByKb.putIfAbsent(
          p.kbId,
          () => <String, FakeKbNoteRecord>{},
        );
        final existing = kbNotes[relPath];
        final created = existing == null;
        final note =
            existing ??
            (kbNotes[relPath] = FakeKbNoteRecord(
              kbId: p.kbId,
              relPath: relPath,
              title: date,
              rawContent: '# $date 今日日记\n\n- [ ] 今日计划\n',
            ));
        t.respondSuccess(
          req.id,
          KbDailyOpenResult(created: created, note: note.toDetail()).toJson(),
        );
      case RpcMethods.kbSearch:
        final p = KbSearchParams.fromJson(params);
        final kbId = p.kbId ?? (kbs.isNotEmpty ? kbs.first.id : 'kb_arch');
        final notes = notesByKb[kbId] ?? const <String, FakeKbNoteRecord>{};
        final q = p.query.text?.trim().toLowerCase() ?? '';
        final hits = <KbSearchHit>[];
        for (final note in notes.values) {
          if (p.query.filter case final KbFilterExprCondition condition) {
            final value = note.properties[condition.field];
            if (condition.cmp == KbFilterOp.eq && value != condition.value) {
              continue;
            }
            if (condition.cmp == KbFilterOp.contains &&
                (value is! List || !value.contains(condition.value))) {
              continue;
            }
          }
          if (p.query.folderPrefix != null &&
              !note.relPath.startsWith(p.query.folderPrefix!)) {
            continue;
          }
          if (p.query.tags.isNotEmpty &&
              !p.query.tags.every((tag) => note.tags.contains(tag))) {
            continue;
          }
          if (p.query.noteTypes.isNotEmpty &&
              !p.query.noteTypes.contains(note.noteType)) {
            continue;
          }
          if (q.isEmpty ||
              note.title.toLowerCase().contains(q) ||
              note.rawContent.toLowerCase().contains(q)) {
            hits.add(
              KbSearchHit(
                kbId: kbId,
                note: note.toSummary(),
                score: 1.0,
                snippet: note.rawContent.split('\n').take(2).join(' '),
              ),
            );
          }
        }
        t.respondSuccess(
          req.id,
          KbSearchResult(hits: hits, totalCount: hits.length).toJson(),
        );
      case RpcMethods.kbLinksBacklinks:
        final p = KbLinksBacklinksParams.fromJson(params);
        final targetPath = p.relPath ?? '';
        final targetStem = targetPath.replaceAll('.md', '');
        final backlinks = <KbBacklinkItem>[];
        for (final other
            in (notesByKb[p.kbId]?.values ?? const <FakeKbNoteRecord>[])) {
          if (other.relPath != targetPath &&
              other.rawContent.contains('[[$targetStem')) {
            backlinks.add(
              KbBacklinkItem(
                contextSnippet: '本文被 [[$targetStem]] 引用。',
                kind: KbLinkKind.wikilink,
                lineNo: 3,
                rawTarget: targetStem,
                sourceNoteKey: other.noteKey,
                sourceRelPath: other.relPath,
                sourceTitle: other.title,
              ),
            );
          }
        }
        t.respondSuccess(
          req.id,
          KbLinksBacklinksResult(
            kbId: p.kbId,
            noteKey: p.noteKey ?? 'path:$targetPath',
            backlinks: backlinks,
          ).toJson(),
        );
      case RpcMethods.kbLinksOutlinks:
        final p = KbLinksOutlinksParams.fromJson(params);
        final note = notesByKb[p.kbId]?[p.relPath];
        final outlinks = <KbOutlinkItem>[];
        if (note != null) {
          final matches = RegExp(
            r'\[\[([^\]|]+)(?:\|([^\]]+))?\]\]',
          ).allMatches(note.rawContent);
          for (final m in matches) {
            final raw = m.group(1)!;
            final alias = m.group(2);
            final candidatePath = raw.endsWith('.md') ? raw : '$raw.md';
            final target = notesByKb[p.kbId]?[candidatePath];
            outlinks.add(
              KbOutlinkItem(
                alias: alias,
                isGhost: target == null,
                kind: KbLinkKind.wikilink,
                normalizedKey: raw.toLowerCase(),
                rawTarget: raw,
                targetNoteKey: target?.noteKey,
                targetRelPath: target?.relPath,
                targetTitle: target?.title,
              ),
            );
          }
        }
        t.respondSuccess(
          req.id,
          KbLinksOutlinksResult(
            kbId: p.kbId,
            noteKey: p.noteKey ?? '',
            outlinks: outlinks,
          ).toJson(),
        );
      case RpcMethods.kbHistoryList:
        final p = KbHistoryListParams.fromJson(params);
        final snaps =
            historyByKb[p.kbId]?[p.relPath] ?? const <FakeKbSnapshotRecord>[];
        t.respondSuccess(
          req.id,
          KbHistoryListResult(
            kbId: p.kbId,
            snapshots: snaps.map((s) => s.summary).toList(),
          ).toJson(),
        );
      case RpcMethods.kbHistoryDiff:
        final p = KbHistoryDiffParams.fromJson(params);
        final snap = _findSnapshot(p.kbId, p.snapshotId);
        if (snap == null) {
          t.respondFailure(
            req.id,
            code: ErrorCode.notFound,
            message: 'snapshot not found',
          );
          return;
        }
        t.respondSuccess(
          req.id,
          KbHistoryDiffResult(
            snapshot: snap.summary,
            snapshotContent: snap.content,
            unifiedDiff:
                '@@ -1,2 +1,2 @@\n-${snap.content.split('\n').first}\n+# 当前版本',
          ).toJson(),
        );
      case RpcMethods.kbHistoryRestore:
        final p = KbHistoryRestoreParams.fromJson(params);
        if (p.batchGroupId != null && p.batchGroupId!.isNotEmpty) {
          final restored = <String>[];
          final map = historyByKb[p.kbId];
          if (map != null) {
            for (final list in map.values) {
              for (final s in list) {
                if (s.summary.batchGroupId == p.batchGroupId) {
                  final note = notesByKb[p.kbId]?[s.summary.relPath];
                  if (note != null) {
                    note.rawContent = s.content;
                    note.revision += 1;
                    restored.add(s.summary.relPath);
                  }
                }
              }
            }
          }
          t.respondSuccess(
            req.id,
            KbHistoryRestoreResult(
              restoredCount: restored.length,
              restoredPaths: restored,
            ).toJson(),
          );
          return;
        }
        final snap = _findSnapshot(p.kbId, p.snapshotId ?? '');
        if (snap == null) {
          t.respondFailure(
            req.id,
            code: ErrorCode.notFound,
            message: 'snapshot not found',
          );
          return;
        }
        final note = notesByKb[p.kbId]?[snap.summary.relPath];
        if (note != null) {
          note.rawContent = snap.content;
          note.revision += 1;
        }
        t.respondSuccess(
          req.id,
          KbHistoryRestoreResult(
            restoredCount: 1,
            restoredPaths: <String>[snap.summary.relPath],
          ).toJson(),
        );
      case RpcMethods.kbAssetUploadChunk:
        final p = KbAssetUploadChunkParams.fromJson(params);
        uploadChunks.add(p);
        if (failAssetUploadMessage != null) {
          t.respondFailure(
            req.id,
            code: ErrorCode.invalidParams,
            message: failAssetUploadMessage!,
          );
          return;
        }
        final chunkBytes = p.dataBase64.isEmpty
            ? Uint8List(0)
            : base64Decode(p.dataBase64);
        if (chunkBytes.length > KbConstants.assetMaxChunkBytes) {
          t.respondFailure(
            req.id,
            code: ErrorCode.payloadTooLarge,
            message: 'chunk exceeds 32 KiB limit',
          );
          return;
        }
        final staged = _stagedUploads.putIfAbsent(
          p.uploadId,
          () => BytesBuilder(copy: false),
        );
        staged.add(chunkBytes);
        if (!p.isFinal) {
          t.respondSuccess(
            req.id,
            KbAssetUploadChunkResult(
              bytesReceived: staged.length,
              completed: false,
              uploadId: p.uploadId,
            ).toJson(),
          );
          return;
        }
        final assembled = _stagedUploads.remove(p.uploadId)!.takeBytes();
        final actualSha = kbSha256Hex(assembled);
        final relPath = p.fileName.contains('/')
            ? p.fileName
            : 'assets/${p.fileName}';
        assetsByKb.putIfAbsent(p.kbId, () => <String, Uint8List>{})[relPath] =
            assembled;
        t.respondSuccess(
          req.id,
          KbAssetUploadChunkResult(
            asset: KbAssetSummary(
              byteSize: assembled.length,
              mimeType: p.mimeType,
              relPath: relPath,
              sha256: actualSha,
            ),
            bytesReceived: assembled.length,
            completed: true,
            uploadId: p.uploadId,
          ).toJson(),
        );
      case RpcMethods.kbAssetReadChunk:
        final p = KbAssetReadChunkParams.fromJson(params);
        readChunks.add(p);
        final data = assetsByKb[p.kbId]?[p.relPath];
        if (data == null) {
          t.respondFailure(
            req.id,
            code: ErrorCode.notFound,
            message: 'asset not found: ${p.relPath}',
          );
          return;
        }
        final sha = kbSha256Hex(data);
        final summary = KbAssetSummary(
          byteSize: data.length,
          mimeType: p.relPath.endsWith('.png')
              ? 'image/png'
              : 'application/octet-stream',
          relPath: p.relPath,
          sha256: sha,
        );
        if (p.ifNoneMatchSha256 != null &&
            p.ifNoneMatchSha256!.toLowerCase() == sha.toLowerCase()) {
          t.respondSuccess(
            req.id,
            KbAssetReadChunkResult(
              asset: summary,
              chunkBytes: 0,
              dataBase64: '',
              hasMore: false,
              notModified: true,
              offset: p.offset,
            ).toJson(),
          );
          return;
        }
        final limit = (p.maxBytes ?? KbConstants.assetMaxChunkBytes).clamp(
          1,
          KbConstants.assetMaxChunkBytes,
        );
        final end = (p.offset + limit) > data.length
            ? data.length
            : (p.offset + limit);
        final slice = Uint8List.sublistView(data, p.offset, end);
        final hasMore = end < data.length;
        t.respondSuccess(
          req.id,
          KbAssetReadChunkResult(
            asset: summary,
            chunkBytes: slice.length,
            dataBase64: base64Encode(slice),
            hasMore: hasMore,
            nextOffset: hasMore ? end : null,
            notModified: false,
            offset: p.offset,
          ).toJson(),
        );
      default:
        t.respondFailure(
          req.id,
          code: ErrorCode.forbidden,
          message: 'method not allowed on mobile: ${req.method}',
        );
    }
  }

  FakeKbSnapshotRecord? _findSnapshot(KbId kbId, KbSnapshotId snapId) {
    final map = historyByKb[kbId];
    if (map == null) {
      return null;
    }
    for (final list in map.values) {
      for (final s in list) {
        if (s.summary.id == snapId) {
          return s;
        }
      }
    }
    return null;
  }

  List<KbTreeNode> _buildTree(
    Map<String, FakeKbNoteRecord> notes,
    Map<String, Uint8List> assets, {
    required bool includeAssets,
  }) {
    final folders = <String, List<KbTreeNode>>{};
    final rootNodes = <KbTreeNode>[];

    for (final note in notes.values) {
      final node = KbTreeNode(
        kind: KbTreeNodeKind.note,
        name: note.relPath.split('/').last,
        noteId: note.noteKey,
        noteKey: note.noteKey,
        contentSha256: kbSha256Utf8(note.rawContent),
        noteType: note.noteType,
        relPath: note.relPath,
        title: note.title,
      );
      final slash = note.relPath.indexOf('/');
      if (slash > 0) {
        final folder = note.relPath.substring(0, slash);
        folders.putIfAbsent(folder, () => <KbTreeNode>[]).add(node);
      } else {
        rootNodes.add(node);
      }
    }

    if (includeAssets) {
      for (final entry in assets.entries) {
        final node = KbTreeNode(
          kind: KbTreeNodeKind.asset,
          name: entry.key.split('/').last,
          relPath: entry.key,
          byteSize: entry.value.length,
        );
        final slash = entry.key.indexOf('/');
        if (slash > 0) {
          final folder = entry.key.substring(0, slash);
          folders.putIfAbsent(folder, () => <KbTreeNode>[]).add(node);
        } else {
          rootNodes.add(node);
        }
      }
    }

    final result = <KbTreeNode>[
      for (final entry in folders.entries)
        KbTreeNode(
          kind: KbTreeNodeKind.folder,
          name: entry.key,
          relPath: entry.key,
          children: entry.value,
        ),
      ...rootNodes,
    ];
    return result;
  }
}

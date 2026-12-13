import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../../app/theme.dart';
import '../../core/agent_accent_badge.dart';
import '../../core/formatters.dart';
import '../../core/image_attachment_picker.dart';
import '../../state/providers.dart';
import '../thread/attachment_widgets.dart';

/// Flat hairline modal bottom sheet to create a new Thread (`thread.create`)
/// with Project, Agent instance, Model, PermissionMode, PlanMode, and prompt.
class NewThreadSheet extends ConsumerStatefulWidget {
  const NewThreadSheet({super.key, this.initialProjectId});

  final ProjectId? initialProjectId;

  @override
  ConsumerState<NewThreadSheet> createState() => _NewThreadSheetState();
}

class _NewThreadSheetState extends ConsumerState<NewThreadSheet> {
  final TextEditingController _promptController = TextEditingController();
  ProjectId? _selectedProjectId;
  String? _selectedInstanceId;
  String? _selectedModelId;
  String? _selectedEffort;
  ThreadDraftOptionsResult? _projectDraftOptions;
  late final HostId? _openingHost;
  HostId? _draftHostId;
  int? _draftSession;
  int? _appliedRevision;
  bool _loadingOptions = true;
  int _draftRequest = 0;
  bool _pickedInstance = false;
  bool _needsNewSelection = false;
  final Map<String, String?> _modelEffortPrefs = <String, String?>{};
  final List<StagedImageAttachment> _stagedAttachments =
      <StagedImageAttachment>[];
  String? _attachmentError;
  int _nextAttachmentSeq = 0;
  PermissionMode _permissionMode = PermissionMode.fullAccess;
  bool _planMode = false;

  @override
  void initState() {
    super.initState();
    _openingHost = ref.read(connectionProvider).activeHostId;
    final sidebar = ref.read(sidebarProvider);
    final projects = sidebar.activeProjects;
    _selectedProjectId =
        widget.initialProjectId ??
        (projects.isNotEmpty ? projects.first.id : null);

    unawaited(Future<void>.microtask(_loadProjectDraftOptions));
  }

  Future<void> _loadProjectDraftOptions() async {
    if (!mounted) return;
    final request = ++_draftRequest;
    final connection = ref.read(connectionProvider);
    if (connection.activeHostId != _openingHost || !connection.isReady) {
      setState(() => _loadingOptions = false);
      return;
    }
    final revision = ref.read(sidebarProvider).agentRevision;
    final project = _selectedProjectId;
    if (!_loadingOptions) setState(() => _loadingOptions = true);
    final loaded = await ref
        .read(sidebarProvider.notifier)
        .loadDraftOptions(projectId: project);
    if (!mounted || request != _draftRequest || project != _selectedProjectId) {
      return;
    }
    final current = ref.read(connectionProvider);
    if (current.activeHostId != _openingHost ||
        current.rpcSessionId != connection.rpcSessionId) {
      return;
    }
    setState(() {
      _loadingOptions = false;
      _projectDraftOptions = loaded;
      _draftHostId = connection.activeHostId;
      _draftSession = connection.rpcSessionId;
      _appliedRevision = revision;
      // A failed refresh must not lose the draft's account. The sheet stays
      // unavailable until a later, successful response for this project.
      if (loaded == null) return;
      final hasContent =
          _promptController.text.trim().isNotEmpty ||
          _stagedAttachments.isNotEmpty;
      final keepAccount =
          _selectedInstanceId != null && (_pickedInstance || hasContent);
      final unavailable = _currentInstance(loaded) == null;
      if (keepAccount && unavailable) _needsNewSelection = true;
      if (!keepAccount || unavailable) {
        _pickedInstance = false;
        _selectedInstanceId = null;
        _selectedModelId = _needsNewSelection ? null : loaded.defaultModelId;
        _selectedEffort = null;
      }
      if (!_needsNewSelection) _applyDraftOptionsDefaults(loaded);
    });
  }

  ThreadDraftOptionsResult? _draftOptionsFor(SidebarState sidebar) {
    final connection = ref.read(connectionProvider);
    if (!connection.isReady ||
        _openingHost != connection.activeHostId ||
        sidebar.hostId != _openingHost ||
        _draftHostId != _openingHost ||
        _draftSession != connection.rpcSessionId ||
        _appliedRevision != sidebar.agentRevision) {
      return null;
    }
    return _projectDraftOptions;
  }

  List<AgentModelOption> _visibleModels(AgentInstanceOption? instance) =>
      instance == null
      ? const []
      : instance.models
            .where(
              (m) =>
                  !instance.hiddenModels.contains(m.id) &&
                  m.id.toLowerCase() != 'default',
            )
            .toList(growable: false);

  String _modelTitle(AgentModelOption model, AgentInstanceOption? instance) {
    if (instance?.driverKind != 'fx' || !model.id.contains(':')) {
      return model.displayName;
    }
    final backend = model.id.split(':').first;
    return '${model.displayName} · $backend';
  }

  static bool _isSelectable(AgentInstanceOption instance) =>
      instance.enabled &&
      instance.available &&
      instance.authState != AgentAuthState.unauthenticated &&
      instance.authState != AgentAuthState.needsReauth;

  @override
  void dispose() {
    _promptController.dispose();
    super.dispose();
  }

  void _applyDraftOptionsDefaults(ThreadDraftOptionsResult? options) {
    if (options == null || options.instances.isEmpty) {
      return;
    }
    AgentInstanceOption? selected;
    if (_selectedInstanceId != null) {
      for (final inst in options.instances) {
        if (inst.id == _selectedInstanceId && _isSelectable(inst)) {
          selected = inst;
          break;
        }
      }
    }
    selected ??= _findDefaultInstance(options);
    _selectedInstanceId = selected?.id;
    if (selected != null) {
      _syncFieldsForInstance(selected);
    }
  }

  AgentInstanceOption? _findDefaultInstance(ThreadDraftOptionsResult options) {
    if (options.defaultInstanceId != null) {
      for (final inst in options.instances) {
        if (inst.id == options.defaultInstanceId && _isSelectable(inst)) {
          return inst;
        }
      }
    }
    for (final inst in options.instances) {
      if (_isSelectable(inst)) {
        return inst;
      }
    }
    return null;
  }

  static String _effortPrefKey(String instanceId, String modelId) =>
      '$instanceId::$modelId';

  static String? _matchModelEffort(AgentModelOption model, String? raw) {
    final normalized = normalizeEffortValue(raw);
    if (normalized == null) {
      return null;
    }
    final lower = normalized.toLowerCase();
    for (final option in model.efforts) {
      if (option.value.toLowerCase() == lower) {
        return option.value;
      }
    }
    return null;
  }

  AgentModelOption? _currentModel(AgentInstanceOption? instance) {
    final visible = _visibleModels(instance);
    if (instance == null || visible.isEmpty) {
      return null;
    }
    final targetId = _selectedModelId ?? instance.defaultModelId;
    if (targetId != null) {
      for (final model in visible) {
        if (model.id == targetId) {
          return model;
        }
      }
    }
    return visible.first;
  }

  void _saveEffortPref(AgentInstanceOption? instance) {
    final model = _currentModel(instance);
    if (instance == null || model == null || model.efforts.isEmpty) {
      return;
    }
    _modelEffortPrefs[_effortPrefKey(instance.id, model.id)] =
        _matchModelEffort(model, _selectedEffort);
  }

  void _reconcileEffortForModel(
    AgentInstanceOption? instance, {
    bool preserveIfValid = true,
  }) {
    final model = _currentModel(instance);
    if (instance == null || model == null || model.efforts.isEmpty) {
      _selectedEffort = null;
      return;
    }
    final prefKey = _effortPrefKey(instance.id, model.id);
    if (_modelEffortPrefs.containsKey(prefKey)) {
      _selectedEffort = _matchModelEffort(model, _modelEffortPrefs[prefKey]);
      return;
    }
    if (preserveIfValid) {
      final matched = _matchModelEffort(model, _selectedEffort);
      if (matched != null) {
        _selectedEffort = matched;
        return;
      }
    }
    _selectedEffort = null;
  }

  String? _effectiveSelectedEffort(AgentModelOption? model) {
    if (model == null || model.efforts.isEmpty) {
      return null;
    }
    return _matchModelEffort(model, _selectedEffort);
  }

  void _syncFieldsForInstance(AgentInstanceOption instance) {
    final visible = _visibleModels(instance);
    final preferred = instance.defaultModelId;
    if (visible.isEmpty) {
      _selectedModelId =
          instance.hiddenModels.contains(preferred) ||
              preferred?.toLowerCase() == 'default'
          ? null
          : preferred;
    } else if (!visible.any((m) => m.id == _selectedModelId)) {
      _selectedModelId = visible.any((m) => m.id == preferred)
          ? preferred
          : visible.first.id;
    }
    _reconcileEffortForModel(instance);

    final supported = instance.supportedPermissionModes;
    if (supported.isNotEmpty && !supported.contains(_permissionMode)) {
      _permissionMode = supported.contains(PermissionMode.fullAccess)
          ? PermissionMode.fullAccess
          : supported.first;
    }
    if (!instance.supportsPlanMode) {
      _planMode = false;
    }
  }

  AgentInstanceOption? _currentInstance(ThreadDraftOptionsResult? options) {
    if (options == null || _selectedInstanceId == null) {
      return null;
    }
    for (final inst in options.instances) {
      if (inst.id == _selectedInstanceId && _isSelectable(inst)) {
        return inst;
      }
    }
    return null;
  }

  Future<void> _pickAttachments() async {
    final remaining = mobileMaxComposerAttachments - _stagedAttachments.length;
    if (remaining <= 0) {
      setState(() {
        _attachmentError = '单条消息最多附加 $mobileMaxComposerAttachments 张图片。';
      });
      return;
    }
    final source = await showImageSourceSheet(context);
    if (source == null || !mounted) {
      return;
    }
    final picker = ref.read(imageAttachmentPickerProvider);
    List<PickedImageAttachment> picked;
    try {
      picked = await picker.pickImages(source: source, maxRemaining: remaining);
    } catch (err) {
      if (mounted) {
        setState(() {
          _attachmentError = '选择图片失败：${describeError(err)}';
        });
      }
      return;
    }
    if (!mounted || picked.isEmpty) {
      return;
    }

    setState(() {
      _attachmentError = null;
    });

    for (final item in picked.take(remaining)) {
      final sizeError = validateMobileImageSize(item.bytes.length);
      if (sizeError != null) {
        setState(() {
          _attachmentError = sizeError;
        });
        continue;
      }
      final localId = 'new-att-${++_nextAttachmentSeq}';
      setState(() {
        _stagedAttachments.add(
          StagedImageAttachment(
            localId: localId,
            fileName: item.fileName,
            previewBytes: item.bytes,
            isUploading: true,
          ),
        );
      });
      unawaited(_uploadStagedAttachment(localId, item));
    }
  }

  Future<void> _uploadStagedAttachment(
    String localId,
    PickedImageAttachment item,
  ) async {
    try {
      final uploaded = await ref
          .read(sidebarProvider.notifier)
          .uploadAttachment(
            bytes: item.bytes,
            fileName: item.fileName,
            mimeType: item.mimeType,
          );
      if (!mounted) {
        return;
      }
      ref
          .read(threadProvider.notifier)
          .seedAttachmentBytes(uploaded.id, item.bytes);
      final idx = _stagedAttachments.indexWhere((e) => e.localId == localId);
      if (idx == -1) {
        return;
      }
      setState(() {
        _stagedAttachments[idx] = _stagedAttachments[idx].copyWith(
          attachment: uploaded,
          isUploading: false,
          clearError: true,
        );
      });
    } catch (err) {
      if (!mounted) {
        return;
      }
      final idx = _stagedAttachments.indexWhere((e) => e.localId == localId);
      final msg = describeError(err);
      setState(() {
        _attachmentError = msg;
        if (idx != -1) {
          _stagedAttachments[idx] = _stagedAttachments[idx].copyWith(
            isUploading: false,
            errorMessage: msg,
          );
        }
      });
    }
  }

  void _removeStagedAttachment(String localId) {
    setState(() {
      _stagedAttachments.removeWhere((item) => item.localId == localId);
      if (_stagedAttachments.every((item) => item.errorMessage == null)) {
        _attachmentError = null;
      }
    });
  }

  Future<void> _submit() async {
    final projectId = _selectedProjectId;
    final instanceId = _selectedInstanceId;
    final text = _promptController.text.trim();
    final hasUploading = _stagedAttachments.any((item) => item.isUploading);
    final uploadedIds = _stagedAttachments
        .where((item) => item.attachment != null)
        .map((item) => item.attachment!.id)
        .toList(growable: false);
    if (projectId == null ||
        instanceId == null ||
        hasUploading ||
        (text.isEmpty && uploadedIds.isEmpty)) {
      return;
    }
    final sidebar = ref.read(sidebarProvider);
    final currentInstance = _currentInstance(_draftOptionsFor(sidebar));
    if (currentInstance == null ||
        !sidebar.activeProjects.any((project) => project.id == projectId)) {
      return;
    }
    final currentModel = _currentModel(currentInstance);
    final result = await ref
        .read(sidebarProvider.notifier)
        .createThread(
          projectId: projectId,
          instanceId: instanceId,
          modelId: _selectedModelId,
          effort: _effectiveSelectedEffort(currentModel),
          permissionMode: _permissionMode,
          planMode: _planMode,
          text: text,
          attachmentIds: uploadedIds,
        );
    if (result != null && mounted) {
      Navigator.of(context).pop<ThreadCreateResult>(result);
    }
  }

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    ref.listen(sidebarProvider.select((s) => s.agentRevision), (before, after) {
      unawaited(Future<void>.microtask(_loadProjectDraftOptions));
    });
    ref.listen(
      connectionProvider.select(
        (s) => (s.activeHostId, s.rpcSessionId, s.isReady),
      ),
      (before, after) {
        unawaited(Future<void>.microtask(_loadProjectDraftOptions));
      },
    );
    final sidebar = ref.watch(sidebarProvider);
    final projects = sidebar.activeProjects;
    final options = _draftOptionsFor(sidebar);
    final instances =
        options?.instances.where(_isSelectable).toList() ??
        const <AgentInstanceOption>[];
    final currentInstance = _currentInstance(options);
    final models = _visibleModels(currentInstance);
    final currentModel = _currentModel(currentInstance);
    final efforts = currentModel?.efforts ?? const <ModelEffortOption>[];
    final permissionChoices =
        (currentInstance != null &&
            currentInstance.supportedPermissionModes.isNotEmpty)
        ? currentInstance.supportedPermissionModes
        : const <PermissionMode>[
            PermissionMode.fullAccess,
            PermissionMode.auto,
            PermissionMode.autoAcceptEdits,
            PermissionMode.approvalRequired,
          ];

    final hasUploading = _stagedAttachments.any((item) => item.isUploading);
    final hasReadyAttachments = _stagedAttachments.any(
      (item) => item.attachment != null,
    );
    final canSubmit =
        !sidebar.isCreatingThread &&
        !hasUploading &&
        _selectedProjectId != null &&
        currentInstance != null &&
        (_promptController.text.trim().isNotEmpty || hasReadyAttachments);

    final bottomInset = MediaQuery.of(context).viewInsets.bottom;

    return Container(
      decoration: BoxDecoration(
        color: c.elevated,
        borderRadius: const BorderRadius.vertical(top: Radius.circular(20)),
      ),
      child: Padding(
        padding: EdgeInsets.only(bottom: bottomInset),
        child: SingleChildScrollView(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              const SizedBox(height: 10),
              Center(
                child: Container(
                  width: 36,
                  height: 4,
                  decoration: BoxDecoration(
                    color: c.controlBorder,
                    borderRadius: BorderRadius.circular(2),
                  ),
                ),
              ),
              Padding(
                padding: const EdgeInsets.fromLTRB(16, 10, 8, 10),
                child: Row(
                  children: <Widget>[
                    Text(
                      '新建会话',
                      style: TextStyle(
                        fontSize: 16,
                        fontWeight: FontWeight.w600,
                        color: c.textPrimary,
                      ),
                    ),
                    const Spacer(),
                    IconButton(
                      tooltip: '关闭',
                      visualDensity: VisualDensity.compact,
                      onPressed: () => Navigator.of(context).pop(),
                      icon: Icon(
                        Icons.close_rounded,
                        size: 20,
                        color: c.textSecondary,
                      ),
                    ),
                  ],
                ),
              ),
              const PigcodeHairline(),
              if (_loadingOptions && _draftRequest <= 1 && options == null)
                Padding(
                  padding: const EdgeInsets.symmetric(vertical: 40),
                  child: Center(
                    child: SizedBox(
                      width: 22,
                      height: 22,
                      child: CircularProgressIndicator(
                        strokeWidth: 2,
                        color: c.textPrimary,
                      ),
                    ),
                  ),
                )
              else ...<Widget>[
                Padding(
                  padding: const EdgeInsets.symmetric(horizontal: 16),
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: <Widget>[
                      _SheetDropdownRow<ProjectId>(
                        label: '所属项目',
                        fieldKey: const ValueKey<String>(
                          'new-thread-project-dropdown',
                        ),
                        value: projects.any((p) => p.id == _selectedProjectId)
                            ? _selectedProjectId
                            : null,
                        items: projects
                            .map(
                              (project) => DropdownMenuItem<ProjectId>(
                                value: project.id,
                                child: Text(
                                  project.name,
                                  overflow: TextOverflow.ellipsis,
                                ),
                              ),
                            )
                            .toList(growable: false),
                        onChanged: (value) {
                          setState(() {
                            _selectedProjectId = value;
                            _needsNewSelection = false;
                            _projectDraftOptions = null;
                            _pickedInstance = false;
                            _selectedInstanceId = null;
                            _selectedModelId = null;
                          });
                          unawaited(_loadProjectDraftOptions());
                        },
                      ),
                      const PigcodeHairline(),
                      if (instances.isEmpty)
                        Padding(
                          padding: const EdgeInsets.symmetric(vertical: 12),
                          child: Row(
                            children: [
                              Expanded(
                                child: Text(
                                  _loadingOptions
                                      ? '正在读取项目可用的 Agent…'
                                      : options == null
                                      ? '未能读取此项目的 Agent'
                                      : '此项目暂无可用 Agent',
                                  style: TextStyle(
                                    fontSize: 14,
                                    color: c.textSecondary,
                                  ),
                                ),
                              ),
                              if (!_loadingOptions)
                                TextButton(
                                  onPressed: _loadProjectDraftOptions,
                                  child: const Text('刷新'),
                                ),
                            ],
                          ),
                        )
                      else
                        _SheetDropdownRow<String>(
                          label: 'Agent 实例',
                          subtitle: _needsNewSelection ? '原实例已不可用，请重新选择' : null,
                          hint: '选择实例',
                          fieldKey: const ValueKey<String>(
                            'new-thread-instance-dropdown',
                          ),
                          value:
                              instances.any((i) => i.id == _selectedInstanceId)
                              ? _selectedInstanceId
                              : null,
                          items: instances
                              .map(
                                (inst) => DropdownMenuItem<String>(
                                  value: inst.id,
                                  child: Row(
                                    children: <Widget>[
                                      AgentAccentBadge.fromInstance(
                                        inst,
                                        size: 18,
                                        dotSize: 5.5,
                                        ringColor: c.elevated,
                                      ),
                                      const SizedBox(width: 8),
                                      Expanded(
                                        child: Text(
                                          resolveInstanceDisplayLabel(
                                            instance: inst,
                                            choices: instances,
                                          ),
                                          overflow: TextOverflow.ellipsis,
                                        ),
                                      ),
                                    ],
                                  ),
                                ),
                              )
                              .toList(growable: false),
                          onChanged: (value) {
                            if (value == null) {
                              return;
                            }
                            final current = _draftOptionsFor(
                              ref.read(sidebarProvider),
                            );
                            final matched = current?.instances
                                .where((i) => i.id == value && _isSelectable(i))
                                .firstOrNull;
                            if (matched == null) return;
                            setState(() {
                              _saveEffortPref(currentInstance);
                              _pickedInstance = true;
                              if (_selectedInstanceId != value) {
                                _selectedModelId = null;
                                _selectedEffort = null;
                              }
                              _needsNewSelection = false;
                              _selectedInstanceId = value;
                              _syncFieldsForInstance(matched);
                            });
                          },
                        ),
                      if (models.isNotEmpty) ...<Widget>[
                        const PigcodeHairline(),
                        _SheetDropdownRow<String>(
                          label: '模型',
                          fieldKey: const ValueKey<String>(
                            'new-thread-model-dropdown',
                          ),
                          value: models.any((m) => m.id == _selectedModelId)
                              ? _selectedModelId
                              : null,
                          items: models
                              .map(
                                (model) => DropdownMenuItem<String>(
                                  value: model.id,
                                  child: Text(
                                    _modelTitle(model, currentInstance),
                                    overflow: TextOverflow.ellipsis,
                                  ),
                                ),
                              )
                              .toList(growable: false),
                          onChanged: (value) {
                            setState(() {
                              _saveEffortPref(currentInstance);
                              _pickedInstance = true;
                              _selectedModelId = value;
                              _reconcileEffortForModel(currentInstance);
                            });
                          },
                        ),
                      ],
                      if (efforts.isNotEmpty) ...<Widget>[
                        const PigcodeHairline(),
                        _EffortPickerRow(
                          options: efforts,
                          selectedValue: _effectiveSelectedEffort(currentModel),
                          onSelected: (next) {
                            setState(() {
                              _selectedEffort = next;
                              if (currentInstance != null &&
                                  currentModel != null) {
                                _modelEffortPrefs[_effortPrefKey(
                                      currentInstance.id,
                                      currentModel.id,
                                    )] =
                                    next;
                              }
                            });
                          },
                        ),
                      ],
                      const PigcodeHairline(),
                      _SheetDropdownRow<PermissionMode>(
                        label: '权限模式',
                        subtitle: permissionModeDescription(_permissionMode),
                        fieldKey: const ValueKey<String>(
                          'new-thread-permission-dropdown',
                        ),
                        value: permissionChoices.contains(_permissionMode)
                            ? _permissionMode
                            : permissionChoices.first,
                        items: permissionChoices
                            .map(
                              (mode) => DropdownMenuItem<PermissionMode>(
                                value: mode,
                                child: Text(permissionModeLabel(mode)),
                              ),
                            )
                            .toList(growable: false),
                        onChanged: (value) {
                          if (value != null) {
                            setState(() {
                              _permissionMode = value;
                            });
                          }
                        },
                      ),
                      const PigcodeHairline(),
                      _PlanModeFlatRow(
                        enabled: currentInstance?.supportsPlanMode == true,
                        value: _planMode,
                        onChanged: (value) {
                          setState(() {
                            _planMode = value;
                          });
                        },
                      ),
                      const PigcodeHairline(),
                      const SizedBox(height: 14),
                      Wrap(
                        alignment: WrapAlignment.spaceBetween,
                        crossAxisAlignment: WrapCrossAlignment.center,
                        spacing: 8,
                        children: <Widget>[
                          Text(
                            '首条消息',
                            style: TextStyle(
                              fontSize: 12.5,
                              fontWeight: FontWeight.w500,
                              color: c.textSecondary,
                            ),
                          ),
                          TextButton.icon(
                            key: const ValueKey<String>(
                              'new-thread-attach-image-button',
                            ),
                            style: TextButton.styleFrom(
                              foregroundColor: c.textSecondary,
                              padding: const EdgeInsets.symmetric(
                                horizontal: 8,
                                vertical: 4,
                              ),
                              minimumSize: const Size(0, 28),
                              tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                            ),
                            onPressed:
                                _stagedAttachments.length >=
                                    mobileMaxComposerAttachments
                                ? null
                                : () => unawaited(_pickAttachments()),
                            icon: const Icon(
                              Icons.add_photo_alternate_outlined,
                              size: 16,
                            ),
                            label: Text(
                              _stagedAttachments.isEmpty
                                  ? '添加图片'
                                  : '图片（${_stagedAttachments.length}/$mobileMaxComposerAttachments）',
                              style: const TextStyle(fontSize: 12.5),
                            ),
                          ),
                        ],
                      ),
                      if (_attachmentError != null) ...<Widget>[
                        const SizedBox(height: 6),
                        Text(
                          _attachmentError!,
                          key: const ValueKey<String>(
                            'new-thread-attachment-error',
                          ),
                          style: TextStyle(fontSize: 12, color: c.danger),
                        ),
                      ],
                      if (_stagedAttachments.isNotEmpty) ...<Widget>[
                        const SizedBox(height: 6),
                        StagedAttachmentStrip(
                          attachments: _stagedAttachments,
                          onRemove: _removeStagedAttachment,
                          padding: const EdgeInsets.symmetric(vertical: 4),
                        ),
                      ],
                      const SizedBox(height: 8),
                      TextField(
                        key: const ValueKey<String>('new-thread-prompt-input'),
                        controller: _promptController,
                        minLines: 2,
                        maxLines: 5,
                        onChanged: (_) => setState(() {}),
                        style: TextStyle(
                          fontSize: 15,
                          height: 1.5,
                          color: c.textPrimary,
                        ),
                        decoration: InputDecoration(
                          hintText: '描述要交给 Agent 处理的需求或问题…',
                          hintStyle: TextStyle(
                            fontSize: 14.5,
                            color: c.textMuted,
                          ),
                          filled: true,
                          fillColor: c.field,
                          contentPadding: const EdgeInsets.symmetric(
                            horizontal: 14,
                            vertical: 12,
                          ),
                          border: OutlineInputBorder(
                            borderRadius: BorderRadius.circular(14),
                            borderSide: BorderSide(
                              color: c.hairline,
                              width: 0.5,
                            ),
                          ),
                          enabledBorder: OutlineInputBorder(
                            borderRadius: BorderRadius.circular(14),
                            borderSide: BorderSide(
                              color: c.hairline,
                              width: 0.5,
                            ),
                          ),
                          focusedBorder: OutlineInputBorder(
                            borderRadius: BorderRadius.circular(14),
                            borderSide: BorderSide(
                              color: c.focusBorder,
                              width: 0.9,
                            ),
                          ),
                        ),
                      ),
                      const SizedBox(height: 16),
                      ConstrainedBox(
                        constraints: const BoxConstraints(minHeight: 44),
                        child: FilledButton(
                          key: const ValueKey<String>(
                            'new-thread-submit-button',
                          ),
                          style: FilledButton.styleFrom(
                            backgroundColor: c.primaryBg,
                            foregroundColor: c.primaryFg,
                            disabledBackgroundColor: c.selected,
                            disabledForegroundColor: c.textMuted,
                            shape: const StadiumBorder(),
                          ),
                          onPressed: canSubmit ? _submit : null,
                          child: sidebar.isCreatingThread
                              ? SizedBox(
                                  width: 16,
                                  height: 16,
                                  child: CircularProgressIndicator(
                                    strokeWidth: 2,
                                    color: c.primaryFg,
                                  ),
                                )
                              : const Text(
                                  '创建并开始运行',
                                  textAlign: TextAlign.center,
                                  style: TextStyle(
                                    fontSize: 14,
                                    fontWeight: FontWeight.w500,
                                  ),
                                ),
                        ),
                      ),
                      const SizedBox(height: 16),
                    ],
                  ),
                ),
              ],
            ],
          ),
        ),
      ),
    );
  }
}

class _SheetDropdownRow<T> extends StatelessWidget {
  const _SheetDropdownRow({
    required this.label,
    required this.fieldKey,
    required this.value,
    required this.items,
    required this.onChanged,
    this.subtitle,
    this.hint,
  });

  final String label;
  final String? subtitle;
  final String? hint;
  final Key fieldKey;
  final T? value;
  final List<DropdownMenuItem<T>> items;
  final ValueChanged<T?> onChanged;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final heading = Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: <Widget>[
        Text(
          label,
          style: TextStyle(
            fontSize: 14,
            fontWeight: FontWeight.w500,
            color: c.textPrimary,
          ),
        ),
        if (subtitle != null && subtitle!.isNotEmpty) ...<Widget>[
          const SizedBox(height: 2),
          Text(subtitle!, style: TextStyle(fontSize: 11.5, color: c.textMuted)),
        ],
      ],
    );
    // A shaped Material avoids requesting the text-field baseline from
    // offstage menu items when project-specific options change.
    final dropdown = Material(
      color: c.field,
      shape: StadiumBorder(
        side: BorderSide(color: c.controlBorder, width: 0.5),
      ),
      clipBehavior: Clip.antiAlias,
      child: DropdownButtonHideUnderline(
        child: DropdownButton<T>(
          key: fieldKey,
          padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 9),
          borderRadius: BorderRadius.circular(14),
          focusColor: c.selected,
          value: value,
          hint: hint == null
              ? null
              : Text(hint!, overflow: TextOverflow.ellipsis),
          isDense: true,
          isExpanded: true,
          dropdownColor: c.elevated,
          icon: Icon(
            Icons.keyboard_arrow_down_rounded,
            size: 18,
            color: c.textMuted,
          ),
          style: TextStyle(
            fontSize: 13.5,
            fontWeight: FontWeight.w400,
            color: c.textPrimary,
          ),
          items: items,
          onChanged: onChanged,
        ),
      ),
    );
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 10),
      child: LayoutBuilder(
        builder: (context, constraints) {
          final labelSize = MediaQuery.textScalerOf(context).scale(14);
          if (constraints.maxWidth < labelSize * 20) {
            return Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [heading, const SizedBox(height: 8), dropdown],
            );
          }
          return Row(
            children: [
              Expanded(flex: 4, child: heading),
              const SizedBox(width: 12),
              Expanded(flex: 5, child: dropdown),
            ],
          );
        },
      ),
    );
  }
}

class _EffortPickerRow extends StatelessWidget {
  const _EffortPickerRow({
    required this.options,
    required this.selectedValue,
    required this.onSelected,
  });

  final List<ModelEffortOption> options;
  final String? selectedValue;
  final ValueChanged<String?> onSelected;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    return Padding(
      key: const ValueKey<String>('new-thread-effort-row'),
      padding: const EdgeInsets.symmetric(vertical: 10),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          Text(
            '思考深度',
            style: TextStyle(
              fontSize: 14,
              fontWeight: FontWeight.w500,
              color: c.textPrimary,
            ),
          ),
          const SizedBox(height: 8),
          Wrap(
            spacing: 6,
            runSpacing: 6,
            children: <Widget>[
              _EffortOptionPill(
                key: const ValueKey<String>('new-thread-effort-default'),
                label: '默认',
                selected: selectedValue == null,
                onTap: () => onSelected(null),
              ),
              for (final option in options)
                _EffortOptionPill(
                  key: ValueKey<String>('new-thread-effort-${option.value}'),
                  label: modelEffortLabel(option),
                  selected:
                      selectedValue != null &&
                      selectedValue!.toLowerCase() ==
                          option.value.toLowerCase(),
                  onTap: () => onSelected(option.value),
                ),
            ],
          ),
        ],
      ),
    );
  }
}

class _EffortOptionPill extends StatelessWidget {
  const _EffortOptionPill({
    super.key,
    required this.label,
    required this.selected,
    required this.onTap,
  });

  final String label;
  final bool selected;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    return Semantics(
      button: true,
      selected: selected,
      label: label,
      child: InkWell(
        onTap: onTap,
        borderRadius: BorderRadius.circular(999),
        child: Container(
          padding: const EdgeInsets.symmetric(horizontal: 11, vertical: 5),
          decoration: BoxDecoration(
            color: selected ? c.primaryBg : c.field,
            borderRadius: BorderRadius.circular(999),
            border: selected
                ? null
                : Border.all(color: c.controlBorder, width: 0.5),
          ),
          child: Text(
            label,
            style: TextStyle(
              fontSize: 12.5,
              fontWeight: FontWeight.w500,
              color: selected ? c.primaryFg : c.textSecondary,
            ),
          ),
        ),
      ),
    );
  }
}

class _PlanModeFlatRow extends StatelessWidget {
  const _PlanModeFlatRow({
    required this.enabled,
    required this.value,
    required this.onChanged,
  });

  final bool enabled;
  final bool value;
  final ValueChanged<bool> onChanged;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    return InkWell(
      key: const ValueKey<String>('new-thread-plan-mode-switch'),
      onTap: enabled ? () => onChanged(!value) : null,
      child: Padding(
        padding: const EdgeInsets.symmetric(vertical: 10),
        child: Row(
          children: <Widget>[
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  Text(
                    '计划模式',
                    style: TextStyle(
                      fontSize: 14,
                      fontWeight: FontWeight.w500,
                      color: enabled ? c.textPrimary : c.textMuted,
                    ),
                  ),
                  const SizedBox(height: 2),
                  Text(
                    enabled ? '先制定执行计划再由用户确认执行' : '当前 Agent 实例不支持计划模式',
                    style: TextStyle(fontSize: 11.5, color: c.textMuted),
                  ),
                ],
              ),
            ),
            const SizedBox(width: 12),
            Switch(
              value: value,
              onChanged: enabled ? onChanged : null,
              materialTapTargetSize: MaterialTapTargetSize.shrinkWrap,
            ),
          ],
        ),
      ),
    );
  }
}

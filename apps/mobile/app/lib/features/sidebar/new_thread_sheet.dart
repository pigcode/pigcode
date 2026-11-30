import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../../core/formatters.dart';
import '../../state/providers.dart';

/// Modal bottom sheet to create a new Thread (`thread.create`) with Project,
/// Agent instance, Model, PermissionMode, PlanMode, and initial prompt.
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
  PermissionMode _permissionMode = PermissionMode.fullAccess;
  bool _planMode = false;

  @override
  void initState() {
    super.initState();
    final sidebar = ref.read(sidebarProvider);
    final projects = sidebar.activeProjects;
    _selectedProjectId =
        widget.initialProjectId ??
        (projects.isNotEmpty ? projects.first.id : null);
    _applyDraftOptionsDefaults(sidebar.draftOptions);

    Future<void>.microtask(() async {
      final loaded = await ref
          .read(sidebarProvider.notifier)
          .loadDraftOptions();
      if (mounted && loaded != null) {
        setState(() {
          _applyDraftOptionsDefaults(loaded);
        });
      }
    });
  }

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
        if (inst.id == _selectedInstanceId) {
          selected = inst;
          break;
        }
      }
    }
    selected ??= _findDefaultInstance(options);
    _selectedInstanceId = selected.id;
    _syncFieldsForInstance(selected);
  }

  AgentInstanceOption _findDefaultInstance(ThreadDraftOptionsResult options) {
    if (options.defaultInstanceId != null) {
      for (final inst in options.instances) {
        if (inst.id == options.defaultInstanceId) {
          return inst;
        }
      }
    }
    for (final inst in options.instances) {
      if (inst.available) {
        return inst;
      }
    }
    return options.instances.first;
  }

  void _syncFieldsForInstance(AgentInstanceOption instance) {
    if (instance.models.isEmpty) {
      _selectedModelId = instance.defaultModelId;
    } else if (_selectedModelId == null ||
        !instance.models.any((m) => m.id == _selectedModelId)) {
      _selectedModelId = instance.defaultModelId ?? instance.models.first.id;
    }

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
      if (inst.id == _selectedInstanceId) {
        return inst;
      }
    }
    return null;
  }

  Future<void> _submit() async {
    final projectId = _selectedProjectId;
    final instanceId = _selectedInstanceId;
    final text = _promptController.text.trim();
    if (projectId == null || instanceId == null || text.isEmpty) {
      return;
    }
    final result = await ref
        .read(sidebarProvider.notifier)
        .createThread(
          projectId: projectId,
          instanceId: instanceId,
          modelId: _selectedModelId,
          permissionMode: _permissionMode,
          planMode: _planMode,
          text: text,
        );
    if (result != null && mounted) {
      Navigator.of(context).pop<ThreadCreateResult>(result);
    }
  }

  @override
  Widget build(BuildContext context) {
    final sidebar = ref.watch(sidebarProvider);
    final projects = sidebar.activeProjects;
    final options = sidebar.draftOptions;
    final instances = options?.instances ?? const <AgentInstanceOption>[];
    final currentInstance = _currentInstance(options);
    final models = currentInstance?.models ?? const <AgentModelOption>[];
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

    final canSubmit =
        !sidebar.isCreatingThread &&
        _selectedProjectId != null &&
        _selectedInstanceId != null &&
        _promptController.text.trim().isNotEmpty;

    final theme = Theme.of(context);
    final bottomInset = MediaQuery.of(context).viewInsets.bottom;

    return Padding(
      padding: EdgeInsets.fromLTRB(16, 16, 16, 16 + bottomInset),
      child: SingleChildScrollView(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: <Widget>[
            Row(
              children: <Widget>[
                Text(
                  '新建会话',
                  style: theme.textTheme.titleMedium?.copyWith(
                    fontWeight: FontWeight.w600,
                  ),
                ),
                const Spacer(),
                IconButton(
                  tooltip: '关闭',
                  onPressed: () => Navigator.of(context).pop(),
                  icon: const Icon(Icons.close),
                ),
              ],
            ),
            const SizedBox(height: 12),
            if (sidebar.isLoadingDraftOptions && options == null)
              const Padding(
                padding: EdgeInsets.symmetric(vertical: 24),
                child: Center(child: CircularProgressIndicator()),
              )
            else ...<Widget>[
              DropdownButtonFormField<ProjectId>(
                key: const ValueKey<String>('new-thread-project-dropdown'),
                initialValue: projects.any((p) => p.id == _selectedProjectId)
                    ? _selectedProjectId
                    : null,
                decoration: const InputDecoration(labelText: '所属项目'),
                items: projects
                    .map(
                      (project) => DropdownMenuItem<ProjectId>(
                        value: project.id,
                        child: Text(project.name),
                      ),
                    )
                    .toList(growable: false),
                onChanged: (value) {
                  setState(() {
                    _selectedProjectId = value;
                  });
                },
              ),
              const SizedBox(height: 12),
              DropdownButtonFormField<String>(
                key: const ValueKey<String>('new-thread-instance-dropdown'),
                initialValue: instances.any((i) => i.id == _selectedInstanceId)
                    ? _selectedInstanceId
                    : null,
                decoration: const InputDecoration(labelText: 'Agent 实例'),
                items: instances
                    .map(
                      (inst) => DropdownMenuItem<String>(
                        value: inst.id,
                        child: Text(
                          inst.available
                              ? inst.displayName
                              : '${inst.displayName}（暂不可用）',
                        ),
                      ),
                    )
                    .toList(growable: false),
                onChanged: (value) {
                  if (value == null) {
                    return;
                  }
                  final matched = instances.firstWhere((i) => i.id == value);
                  setState(() {
                    _selectedInstanceId = value;
                    _syncFieldsForInstance(matched);
                  });
                },
              ),
              if (models.isNotEmpty) ...<Widget>[
                const SizedBox(height: 12),
                DropdownButtonFormField<String>(
                  key: const ValueKey<String>('new-thread-model-dropdown'),
                  initialValue: models.any((m) => m.id == _selectedModelId)
                      ? _selectedModelId
                      : null,
                  decoration: const InputDecoration(labelText: '模型'),
                  items: models
                      .map(
                        (model) => DropdownMenuItem<String>(
                          value: model.id,
                          child: Text(model.displayName),
                        ),
                      )
                      .toList(growable: false),
                  onChanged: (value) {
                    setState(() {
                      _selectedModelId = value;
                    });
                  },
                ),
              ],
              const SizedBox(height: 12),
              DropdownButtonFormField<PermissionMode>(
                key: const ValueKey<String>('new-thread-permission-dropdown'),
                initialValue: permissionChoices.contains(_permissionMode)
                    ? _permissionMode
                    : permissionChoices.first,
                decoration: InputDecoration(
                  labelText: '权限模式',
                  helperText: permissionModeDescription(_permissionMode),
                ),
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
              const SizedBox(height: 8),
              SwitchListTile(
                key: const ValueKey<String>('new-thread-plan-mode-switch'),
                contentPadding: EdgeInsets.zero,
                title: const Text('计划模式'),
                subtitle: Text(
                  currentInstance?.supportsPlanMode == false
                      ? '当前 Agent 实例不支持计划模式'
                      : '先制定执行计划再由用户确认执行',
                ),
                value: _planMode,
                onChanged: currentInstance?.supportsPlanMode == false
                    ? null
                    : (value) {
                        setState(() {
                          _planMode = value;
                        });
                      },
              ),
              const SizedBox(height: 8),
              TextField(
                key: const ValueKey<String>('new-thread-prompt-input'),
                controller: _promptController,
                minLines: 2,
                maxLines: 5,
                onChanged: (_) => setState(() {}),
                decoration: const InputDecoration(
                  labelText: '首条消息',
                  hintText: '描述要交给 Agent 处理的需求或问题…',
                  alignLabelWithHint: true,
                ),
              ),
              const SizedBox(height: 16),
              FilledButton.icon(
                key: const ValueKey<String>('new-thread-submit-button'),
                onPressed: canSubmit ? _submit : null,
                icon: sidebar.isCreatingThread
                    ? const SizedBox(
                        width: 16,
                        height: 16,
                        child: CircularProgressIndicator(strokeWidth: 2),
                      )
                    : const Icon(Icons.add_comment_outlined),
                label: const Text('创建并开始运行'),
              ),
            ],
          ],
        ),
      ),
    );
  }
}

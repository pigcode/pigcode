import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

/// Detects the current mobile platform for Noise IK pairing validation.
///
/// Falls back to [DevicePlatform.ios] on desktop test hosts so mobile role
/// validation stays consistent in headless tests.
DevicePlatform detectMobilePlatform() {
  if (Platform.isAndroid) {
    return DevicePlatform.android;
  }
  return DevicePlatform.ios;
}

/// Default human-readable mobile device label sent during pairing.
String defaultMobileDeviceName() {
  if (Platform.isAndroid) {
    return 'Android 手机端';
  }
  return 'iOS 手机端';
}

/// Canonical Chinese display label for [ThreadStatus].
String threadStatusLabel(ThreadStatus status) {
  return switch (status) {
    ThreadStatus.idle => '空闲',
    ThreadStatus.queued => '排队中',
    ThreadStatus.running => '运行中',
    ThreadStatus.waitingApproval => '待处理',
    ThreadStatus.completed => '已完成',
    ThreadStatus.failed => '运行失败',
    ThreadStatus.interrupted => '已中断',
    ThreadStatus.unknown => '未知状态',
  };
}

/// Accent color for a thread status indicator dot.
Color threadStatusColor(ThreadStatus status, ColorScheme scheme) {
  return switch (status) {
    ThreadStatus.running => const Color(0xFF16A34A),
    ThreadStatus.queued => const Color(0xFF2563EB),
    ThreadStatus.waitingApproval => const Color(0xFFD97706),
    ThreadStatus.failed => scheme.error,
    ThreadStatus.interrupted => const Color(0xFF9333EA),
    ThreadStatus.completed => const Color(0xFF0D9488),
    ThreadStatus.idle || ThreadStatus.unknown => scheme.outline,
  };
}

/// Canonical Chinese display label for [RunStatus].
String runStatusLabel(RunStatus status) {
  return switch (status) {
    RunStatus.queued => '运行排队中',
    RunStatus.running => '正在运行',
    RunStatus.waitingApproval => '等待工具审批',
    RunStatus.waitingInput => '等待回答提问',
    RunStatus.completed => '运行完成',
    RunStatus.failed => '运行失败',
    RunStatus.interrupted => '运行已中断',
    RunStatus.unknown => '未知状态',
  };
}

/// Canonical Chinese display label for [PermissionMode].
String permissionModeLabel(PermissionMode mode) {
  return switch (mode) {
    PermissionMode.approvalRequired => '需审批',
    PermissionMode.autoAcceptEdits => '自动接受编辑',
    PermissionMode.auto => '自动模式',
    PermissionMode.fullAccess => '完全权限',
    PermissionMode.unknown => '未知权限',
  };
}

/// Concise explanation of each [PermissionMode] shown in new-thread creation.
String permissionModeDescription(PermissionMode mode) {
  return switch (mode) {
    PermissionMode.approvalRequired => '每次调用受保护工具前均需人工审批',
    PermissionMode.autoAcceptEdits => '自动放行文件编辑，其他高风险操作需审批',
    PermissionMode.auto => '由 Agent 策略自动决策常规操作',
    PermissionMode.fullAccess => '新会话默认模式，允许主机侧全量工具执行',
    PermissionMode.unknown => '未知权限档位',
  };
}

/// Canonical Chinese display label for [ApprovalDecision].
String approvalDecisionLabel(ApprovalDecision decision) {
  return switch (decision) {
    ApprovalDecision.allowOnce => '仅本次允许',
    ApprovalDecision.allowForSession => '本会话允许',
    ApprovalDecision.deny => '拒绝',
    ApprovalDecision.unknown => '未知决定',
  };
}

/// Canonical Chinese display label for [RelayHostStatusState].
String relayHostStatusLabel(RelayHostStatusState? state) {
  return switch (state) {
    RelayHostStatusState.online => '主机在线',
    RelayHostStatusState.sleeping => '主机休眠中',
    RelayHostStatusState.restarting => '主机重启中',
    RelayHostStatusState.exited => '主机已退出',
    RelayHostStatusState.offline => '主机离线',
    RelayHostStatusState.unknown || null => '状态未知',
  };
}

/// Accent color for a host's `relay.watch` availability indicator dot.
Color relayHostStatusColor(RelayHostStatusState? state, ColorScheme scheme) {
  return switch (state) {
    RelayHostStatusState.online => const Color(0xFF16A34A),
    RelayHostStatusState.restarting => const Color(0xFFD97706),
    RelayHostStatusState.sleeping => const Color(0xFF6366F1),
    RelayHostStatusState.exited ||
    RelayHostStatusState.offline ||
    RelayHostStatusState.unknown ||
    null => scheme.outline,
  };
}

/// Formats a 6-digit verification code as `123 456` for effortless visual comparison.
String formatVerificationCode(String code) {
  final trimmed = code.trim();
  if (trimmed.length == 6) {
    return '${trimmed.substring(0, 3)} ${trimmed.substring(3)}';
  }
  return trimmed;
}

/// Formats a short fingerprint prefix for compact display in host cards.
String shortFingerprint(String hexId) {
  if (hexId.length <= 12) {
    return hexId;
  }
  return '${hexId.substring(0, 8)}…${hexId.substring(hexId.length - 4)}';
}

/// Pretty-prints a JSON-like object (e.g. tool input) for compact preview.
String formatCompactJson(Object? value, {int maxChars = 600}) {
  if (value == null) {
    return '';
  }
  String formatted;
  if (value is String) {
    formatted = value;
  } else {
    try {
      formatted = const JsonEncoder.withIndent('  ').convert(value);
    } catch (_) {
      formatted = value.toString();
    }
  }
  if (formatted.length <= maxChars) {
    return formatted;
  }
  return '${formatted.substring(0, maxChars)}\n…（已截断）';
}

/// Formats an ISO-8601 timestamp into a concise local time label (`HH:mm` or `MM-dd HH:mm`).
String formatTimestampShort(String isoString) {
  final parsed = DateTime.tryParse(isoString);
  if (parsed == null) {
    return '';
  }
  final local = parsed.toLocal();
  final now = DateTime.now();
  final hh = local.hour.toString().padLeft(2, '0');
  final mm = local.minute.toString().padLeft(2, '0');
  if (local.year == now.year &&
      local.month == now.month &&
      local.day == now.day) {
    return '$hh:$mm';
  }
  final mo = local.month.toString().padLeft(2, '0');
  final day = local.day.toString().padLeft(2, '0');
  return '$mo-$day $hh:$mm';
}

/// Extracts a concise Chinese error message from transport, RPC, or generic errors.
String describeError(Object error) {
  if (error is SecureLinkException) {
    return switch (error.code) {
      SecureLinkErrorCode.invalidPairingPayload => '配对信息格式无效：${error.message}',
      SecureLinkErrorCode.expiredPairingPayload => '配对二维码已过期，请在主机重新发起配对。',
      SecureLinkErrorCode.rejected => '主机已拒绝本次配对请求。',
      SecureLinkErrorCode.revoked => '此手机端设备已被主机撤销访问权限。',
      SecureLinkErrorCode.incompatible => '协议版本不兼容，请升级主机或手机端。',
      SecureLinkErrorCode.timeout => '连接或握手超时，请检查网络与中继可达性。',
      SecureLinkErrorCode.selfConnectionForbidden => '无法与自身静态公钥配对。',
      SecureLinkErrorCode.noEndpoint => '缺少可用的局域网地址或中继配置。',
      _ => error.message,
    };
  }
  if (error is RelayException) {
    return switch (error.code) {
      RelayErrorCode.hostOffline => '目标主机当前不在线。',
      RelayErrorCode.tokenRejected => '中继令牌校验失败，请更新中继配置。',
      RelayErrorCode.relayBusy => '中继当前连接数已满，请稍后重试。',
      RelayErrorCode.incompatible => '中继协议版本不兼容。',
      RelayErrorCode.timeout => '连接中继超时，请检查网络。',
      _ => error.message,
    };
  }
  if (error is RpcRemoteException) {
    return switch (error.code) {
      ErrorCode.deviceRevoked => '设备权限已被主机撤销，请重新配对。',
      ErrorCode.forbidden => '手机端无权执行此操作。',
      ErrorCode.threadBusy => '当前会话正在运行中，请等待完成或先中断。',
      ErrorCode.runQueueFull => '主机运行队列已满，请稍后重试。',
      ErrorCode.agentUnavailable => '所选 Agent 当前不可用。',
      ErrorCode.commandIdConflict => '幂等命令 ID 冲突，请重新提交。',
      _ => error.message,
    };
  }
  if (error is RpcClientException) {
    return switch (error.code) {
      RpcClientErrorCode.timeout => '请求主机超时，请稍后重试。',
      RpcClientErrorCode.disconnected ||
      RpcClientErrorCode.closed => '与主机的连接已断开。',
      RpcClientErrorCode.cancelled => '请求已取消。',
      _ => error.message,
    };
  }
  return error.toString();
}

import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../app/theme.dart';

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
    ThreadStatus.idle => '已就绪',
    ThreadStatus.queued => '排队中',
    ThreadStatus.running => '运行中',
    ThreadStatus.waitingApproval => '待处理',
    ThreadStatus.completed => '已完成',
    ThreadStatus.failed => '运行失败',
    ThreadStatus.interrupted => '已中断',
    ThreadStatus.unknown => '未知状态',
  };
}

/// Restrained semantic dot color for a [ThreadStatus].
///
/// Follows RFC 04 §2.1: online/running green, pending amber, error red,
/// and neutral muted gray for idle/completed states.
Color threadStatusColor(ThreadStatus status, ColorScheme scheme) {
  final c = scheme.brightness == Brightness.dark
      ? PigcodeColors.dark
      : PigcodeColors.light;
  return switch (status) {
    ThreadStatus.running || ThreadStatus.queued => c.success,
    ThreadStatus.waitingApproval => c.warning,
    ThreadStatus.failed => c.danger,
    ThreadStatus.interrupted ||
    ThreadStatus.completed ||
    ThreadStatus.idle ||
    ThreadStatus.unknown => c.textMuted,
  };
}

/// Whether a [ThreadStatus] dot should be drawn hollow (idle/resting state).
bool threadStatusDotHollow(ThreadStatus status) {
  return status == ThreadStatus.idle || status == ThreadStatus.unknown;
}

/// Formats an Agent identifier into a clean sans-serif display name.
String formatAgentDisplayName(String? agentId) {
  final raw = agentId?.trim();
  if (raw == null || raw.isEmpty) {
    return '';
  }
  return switch (raw.toLowerCase()) {
    'claude' || 'claude-code' => 'Claude Code',
    'codex' => 'Codex',
    'gemini' || 'gemini-cli' => 'Gemini CLI',
    'opencode' => 'OpenCode',
    'antigravity' || 'agy' => 'Antigravity',
    _ => raw,
  };
}

/// Concise Chinese label for a per-model [ModelEffortOption].
String modelEffortLabel(ModelEffortOption option) {
  return switch (option.value.trim().toLowerCase()) {
    'none' => '关',
    'minimal' => '极低',
    'low' => '低',
    'medium' => '中',
    'high' => '高',
    'xhigh' => '超高',
    'max' => '最高',
    _ => option.label.trim().isNotEmpty ? option.label.trim() : option.value,
  };
}

/// Normalizes an optional reasoning effort value before RPC submission.
///
/// Blank strings and literal `'default'` normalize to `null` so the Host uses
/// the model's default effort level.
String? normalizeEffortValue(String? raw) {
  final trimmed = raw?.trim();
  if (trimmed == null ||
      trimmed.isEmpty ||
      trimmed.toLowerCase() == 'default') {
    return null;
  }
  return trimmed;
}

/// Canonical Chinese display label for [RunStatus].
String runStatusLabel(RunStatus status) {
  return switch (status) {
    RunStatus.queued => '排队中',
    RunStatus.running => '运行中',
    RunStatus.waitingApproval => '等待工具审批',
    RunStatus.waitingInput => '等待回答提问',
    RunStatus.completed => '已完成',
    RunStatus.failed => '运行失败',
    RunStatus.interrupted => '已中断',
    RunStatus.unknown => '未知状态',
  };
}

/// Canonical Chinese display label for [PermissionMode].
String permissionModeLabel(PermissionMode mode) {
  return switch (mode) {
    PermissionMode.approvalRequired => '执行前确认',
    PermissionMode.autoAcceptEdits => '自动编辑',
    PermissionMode.auto => '自动模式',
    PermissionMode.fullAccess => '完全访问',
    PermissionMode.unknown => '未知权限',
  };
}

/// Concise explanation of each [PermissionMode] shown in new-thread creation.
String permissionModeDescription(PermissionMode mode) {
  return switch (mode) {
    PermissionMode.approvalRequired => '调用受保护工具前均需确认审批',
    PermissionMode.autoAcceptEdits => '自动放行文件编辑，高风险命令仍需审批',
    PermissionMode.auto => '由 Agent 策略自动决策常规操作',
    PermissionMode.fullAccess => '默认模式，允许主机侧全量工具执行',
    PermissionMode.unknown => '未知权限档位',
  };
}

/// Canonical Chinese display label for [ApprovalDecision].
String approvalDecisionLabel(ApprovalDecision decision) {
  return switch (decision) {
    ApprovalDecision.allowOnce => '允许一次',
    ApprovalDecision.allowForSession => '本会话允许',
    ApprovalDecision.deny => '拒绝',
    ApprovalDecision.unknown => '未知决定',
  };
}

/// Canonical Chinese display label for [RelayHostStatusState].
String relayHostStatusLabel(RelayHostStatusState? state) {
  return switch (state) {
    RelayHostStatusState.online => '在线',
    RelayHostStatusState.sleeping => '休眠中',
    RelayHostStatusState.restarting => '重启中',
    RelayHostStatusState.exited => '已退出',
    RelayHostStatusState.offline => '离线',
    RelayHostStatusState.unknown || null => '离线',
  };
}

/// Restrained semantic dot color for a host's `relay.watch` availability state.
Color relayHostStatusColor(RelayHostStatusState? state, ColorScheme scheme) {
  final c = scheme.brightness == Brightness.dark
      ? PigcodeColors.dark
      : PigcodeColors.light;
  return switch (state) {
    RelayHostStatusState.online => c.success,
    RelayHostStatusState.restarting => c.warning,
    RelayHostStatusState.sleeping ||
    RelayHostStatusState.exited ||
    RelayHostStatusState.offline ||
    RelayHostStatusState.unknown ||
    null => c.textMuted,
  };
}

/// Whether a host availability dot should render as a hollow outline ring.
bool relayHostStatusDotHollow(RelayHostStatusState? state) {
  return state != RelayHostStatusState.online &&
      state != RelayHostStatusState.restarting;
}

/// Formats a 6-digit verification code as `123 456` for effortless comparison.
String formatVerificationCode(String code) {
  final trimmed = code.trim();
  if (trimmed.length == 6) {
    return '${trimmed.substring(0, 3)} ${trimmed.substring(3)}';
  }
  return trimmed;
}

/// Formats a remaining countdown duration in concise Chinese (`2 分 45 秒`).
String formatCountdownDuration(Duration remaining) {
  if (remaining <= Duration.zero) {
    return '即将过期';
  }
  final totalSeconds = remaining.inSeconds;
  final minutes = totalSeconds ~/ 60;
  final seconds = totalSeconds % 60;
  if (minutes > 0) {
    return '$minutes 分 ${seconds.toString().padLeft(2, '0')} 秒';
  }
  return '$seconds 秒';
}

/// Formats a short fingerprint prefix for compact display in host rows.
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

/// Formats an ISO-8601 timestamp into a quiet relative time label for thread rows.
String formatRelativeTimestamp(String isoString, {DateTime? now}) {
  final parsed = DateTime.tryParse(isoString);
  if (parsed == null) {
    return '';
  }
  final local = parsed.toLocal();
  final reference = (now ?? DateTime.now()).toLocal();
  final diff = reference.difference(local);

  if (!diff.isNegative && diff.inSeconds < 60) {
    return '刚刚';
  }
  if (!diff.isNegative && diff.inMinutes < 60) {
    return '${diff.inMinutes} 分钟前';
  }
  if (local.year == reference.year &&
      local.month == reference.month &&
      local.day == reference.day) {
    final hh = local.hour.toString().padLeft(2, '0');
    final mm = local.minute.toString().padLeft(2, '0');
    return '$hh:$mm';
  }
  final yesterday = DateTime(
    reference.year,
    reference.month,
    reference.day - 1,
  );
  if (local.year == yesterday.year &&
      local.month == yesterday.month &&
      local.day == yesterday.day) {
    return '昨天';
  }
  final mo = local.month.toString().padLeft(2, '0');
  final day = local.day.toString().padLeft(2, '0');
  return '$mo-$day';
}

/// Extracts a concise Chinese error message from transport, RPC, or generic errors.
String describeError(Object error) {
  if (error is SecureLinkException) {
    // A failed LAN/relay race wraps the original relay error. Display the
    // actionable reason without echoing the transport's diagnostic string.
    final cause = error.cause;
    if (error.code == SecureLinkErrorCode.connectionFailed &&
        cause is RelayException) {
      return describeError(cause);
    }
    return switch (error.code) {
      SecureLinkErrorCode.invalidPairingPayload =>
        '配对信息无效，请重新扫码或粘贴主机生成的完整配对 JSON。',
      SecureLinkErrorCode.expiredPairingPayload => '配对二维码已过期，请在主机重新发起配对。',
      SecureLinkErrorCode.rejected => '主机已拒绝本次配对请求。',
      SecureLinkErrorCode.revoked => '此手机端设备已被主机撤销访问权限。',
      SecureLinkErrorCode.incompatible => '协议版本不兼容，请升级主机或手机端。',
      SecureLinkErrorCode.timeout => '连接或握手超时，请检查网络与中继可达性。',
      SecureLinkErrorCode.selfConnectionForbidden => '无法与自身静态公钥配对。',
      SecureLinkErrorCode.noEndpoint => '缺少可用的局域网地址或中继配置。',
      SecureLinkErrorCode.connectionFailed => '暂时无法连接主机，请检查网络和中继配置。',
      SecureLinkErrorCode.closed => '连接已断开，请重新连接。',
      SecureLinkErrorCode.handshakeFailed ||
      SecureLinkErrorCode.protocolError => '无法建立加密连接，请检查主机版本和配对信息。',
      SecureLinkErrorCode.rolePlatformMismatch ||
      SecureLinkErrorCode.mobileLanPairingForbidden => '请使用主机生成的手机端配对码。',
      SecureLinkErrorCode.invalidState => '连接状态已变化，请稍后重试。',
    };
  }
  if (error is RelayException) {
    return switch (error.code) {
      RelayErrorCode.hostOffline => '请在电脑上启动主机并检查中继连接。',
      RelayErrorCode.tokenRejected => '中继令牌校验失败，请更新中继配置。',
      RelayErrorCode.relayBusy => '中继当前连接数已满，请稍后重试。',
      RelayErrorCode.incompatible => '中继协议版本不兼容。',
      RelayErrorCode.timeout => '连接中继超时，请检查网络。',
      RelayErrorCode.connectionFailed ||
      RelayErrorCode.closed => '暂时无法连接中继，请检查网络后重试。',
      RelayErrorCode.redirectForbidden ||
      RelayErrorCode.invalidRequest => '中继地址或配置无效，请在主机详情中更新中继。',
      RelayErrorCode.protocolError ||
      RelayErrorCode.controlFrameTooLarge => '中继响应异常，请检查中继服务和版本。',
    };
  }
  if (error is RpcRemoteException) {
    final trimmed = error.message.trim();
    return switch (error.code) {
      ErrorCode.deviceRevoked => '设备权限已被主机撤销，请重新配对。',
      ErrorCode.forbidden => trimmed.isNotEmpty ? trimmed : '手机端无权执行此操作。',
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

final RegExp _mobileMaskedUrlPattern = RegExp(
  r'https?://[A-Za-z0-9._:\-\[\]]+/…(?=$|[\s,.;:!?()\[\]{}<>"'
  "'"
  r'`*_~|\\^、·，。；：！？（）【】「」『』《》“”‘’])',
);

/// Returns `true` when [text] contains host-side mobile redaction placeholders
/// such as `[host path]`, `[REDACTED]`, or masked URL previews, signaling that
/// approval must be verified on Desktop before granting execution.
bool containsMobileRedactedContent(String? text) {
  if (text == null || text.isEmpty) {
    return false;
  }
  return text.contains('[host path]') ||
      text.contains('[REDACTED]') ||
      text.contains('[已脱敏') ||
      text.contains('已配置自定义 URL') ||
      _mobileMaskedUrlPattern.hasMatch(text);
}

/// Recursively inspects an untruncated JSON value (`String`, `Map`, `Iterable`)
/// for mobile redaction markers so placeholders beyond `formatCompactJson`'s
/// display truncation cap never suppress the Desktop verification warning.
bool containsMobileRedactedValue(Object? value) {
  if (value == null) {
    return false;
  }
  if (value is String) {
    return containsMobileRedactedContent(value);
  }
  if (value is Map) {
    for (final entry in value.entries) {
      if (containsMobileRedactedValue(entry.key) ||
          containsMobileRedactedValue(entry.value)) {
        return true;
      }
    }
    return false;
  }
  if (value is Iterable) {
    for (final element in value) {
      if (containsMobileRedactedValue(element)) {
        return true;
      }
    }
  }
  return false;
}

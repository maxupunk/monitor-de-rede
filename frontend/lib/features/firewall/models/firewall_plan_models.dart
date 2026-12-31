import 'package:flutter/foundation.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_ruleset_models.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_target_models.dart';

/// Item individual de diff estruturado em `ApplyPlan.changes[]`.
@immutable
class FirewallPlanChange {
  const FirewallPlanChange({
    required this.kind,
    required this.section,
    required this.itemId,
    required this.label,
    this.before,
    this.after,
  });

  /// `added | modified | removed`
  final String kind;

  /// `defaults | zone | forwarding | address_group | service_group | rule | nat | management_guard`
  final String section;
  final String itemId;
  final String label;
  final String? before;
  final String? after;

  factory FirewallPlanChange.fromJson(Map<String, dynamic> json) {
    return FirewallPlanChange(
      kind: (json['kind'] ?? 'modified').toString(),
      section: (json['section'] ?? 'rule').toString(),
      itemId: (json['itemId'] ?? '').toString(),
      label: (json['label'] ?? '').toString(),
      before: json['before']?.toString(),
      after: json['after']?.toString(),
    );
  }
}

/// Diagnóstico tipado emitido por um driver (`DriverDiagnosticCode`).
@immutable
class DriverDiagnostic {
  const DriverDiagnostic({
    required this.code,
    required this.severity,
    required this.message,
    this.itemId,
  });

  final String code;

  /// `info | warning | blocker` (aceita `error` defensivamente)
  final String severity;
  final String message;
  final String? itemId;

  bool get isBlocker => severity == 'blocker' || severity == 'error';

  factory DriverDiagnostic.fromJson(Map<String, dynamic> json) {
    return DriverDiagnostic(
      code: (json['code'] ?? 'unknown').toString(),
      severity: (json['severity'] ?? 'warning').toString(),
      message: (json['message'] ?? '').toString(),
      itemId: json['itemId']?.toString(),
    );
  }
}

/// Artefato nativo gerado por um driver (`nftables`, `uci_batch`, `nftables_compiled`, `routeros_script`).
@immutable
class RenderedFirewallArtifact {
  const RenderedFirewallArtifact({
    required this.format,
    required this.filename,
    required this.content,
    this.unifiedDiff,
  });

  final FirewallArtifactFormat format;
  final String filename;
  final String content;
  final String? unifiedDiff;

  factory RenderedFirewallArtifact.fromJson(Map<String, dynamic> json) {
    return RenderedFirewallArtifact(
      format: FirewallArtifactFormat.fromWire(json['format']),
      filename: (json['filename'] ?? 'firewall.conf').toString(),
      content: (json['content'] ?? '').toString(),
      unifiedDiff: json['unifiedDiff']?.toString(),
    );
  }
}

/// Resumo de proteção anti-lockout exibido na prévia.
@immutable
class ManagementGuardSummary {
  const ManagementGuardSummary({
    this.enabled = true,
    this.sshPorts = const <int>[22],
    this.managementCidrs = const <String>[],
    this.agentEgressPreserved = true,
    this.establishedPreserved = true,
  });

  final bool enabled;
  final List<int> sshPorts;
  final List<String> managementCidrs;
  final bool agentEgressPreserved;
  final bool establishedPreserved;

  factory ManagementGuardSummary.fromJson(Map<String, dynamic> json) {
    return ManagementGuardSummary(
      enabled: parseBool(json['enabled'], fallback: true),
      sshPorts: asIntList(json['sshPorts']),
      managementCidrs: asStringList(json['managementCidrs']),
      agentEgressPreserved: parseBool(
        json['agentEgressPreserved'],
        fallback: true,
      ),
      establishedPreserved: parseBool(
        json['establishedPreserved'],
        fallback: true,
      ),
    );
  }
}

/// Resultado do `dry_run` executado no alvo.
@immutable
class FirewallDryRunResult {
  const FirewallDryRunResult({
    this.ok = true,
    this.nativeValidated = true,
    this.output,
    this.errors = const <String>[],
  });

  final bool ok;
  final bool nativeValidated;
  final String? output;
  final List<String> errors;

  factory FirewallDryRunResult.fromJson(Map<String, dynamic> json) {
    return FirewallDryRunResult(
      ok: parseBool(json['ok'], fallback: true),
      nativeValidated: parseBool(json['nativeValidated'], fallback: true),
      output: json['output']?.toString(),
      errors: asStringList(json['errors']),
    );
  }
}

/// Plano completo de aplicação (`POST /api/firewall/targets/{id}/plan`).
@immutable
class FirewallApplyPlan {
  const FirewallApplyPlan({
    required this.targetId,
    this.revisionId,
    required this.baseStateHash,
    required this.desiredHash,
    this.changes = const <FirewallPlanChange>[],
    this.warnings = const <DriverDiagnostic>[],
    this.blockers = const <DriverDiagnostic>[],
    this.renderedArtifacts = const <RenderedFirewallArtifact>[],
    this.managementGuardSummary = const ManagementGuardSummary(),
    this.dryRun = const FirewallDryRunResult(),
    this.requiresCommitConfirm = true,
    this.defaultConfirmTimeoutSecs = 60,
    this.simulationOnly = false,
  });

  final int targetId;
  final int? revisionId;
  final String baseStateHash;
  final String desiredHash;
  final List<FirewallPlanChange> changes;
  final List<DriverDiagnostic> warnings;
  final List<DriverDiagnostic> blockers;
  final List<RenderedFirewallArtifact> renderedArtifacts;
  final ManagementGuardSummary managementGuardSummary;
  final FirewallDryRunResult dryRun;
  final bool requiresCommitConfirm;
  final int defaultConfirmTimeoutSecs;
  final bool simulationOnly;

  bool get canProceedToApply =>
      !simulationOnly && blockers.isEmpty && dryRun.ok;

  factory FirewallApplyPlan.fromJson(Map<String, dynamic> json) {
    final rawGuard = json['managementGuardSummary'];
    final rawDryRun = json['dryRun'];
    return FirewallApplyPlan(
      targetId: parseIntOrNull(json['targetId']) ?? 0,
      revisionId: parseIntOrNull(json['revisionId']),
      baseStateHash: (json['baseStateHash'] ?? '').toString(),
      desiredHash: (json['desiredHash'] ?? '').toString(),
      changes: asJsonList(json['changes'], FirewallPlanChange.fromJson),
      warnings: asJsonList(json['warnings'], DriverDiagnostic.fromJson),
      blockers: asJsonList(json['blockers'], DriverDiagnostic.fromJson),
      renderedArtifacts: asJsonList(
        json['renderedArtifacts'],
        RenderedFirewallArtifact.fromJson,
      ),
      managementGuardSummary: rawGuard is Map
          ? ManagementGuardSummary.fromJson(asJsonMap(rawGuard))
          : const ManagementGuardSummary(),
      dryRun: rawDryRun is Map
          ? FirewallDryRunResult.fromJson(asJsonMap(rawDryRun))
          : const FirewallDryRunResult(),
      requiresCommitConfirm: parseBool(
        json['requiresCommitConfirm'],
        fallback: true,
      ),
      defaultConfirmTimeoutSecs:
          parseIntOrNull(json['defaultConfirmTimeoutSecs']) ?? 60,
      simulationOnly: parseBool(json['simulationOnly']),
    );
  }
}

/// Recibo de aplicação (`POST /api/firewall/targets/{id}/apply`).
@immutable
class FirewallApplyReceipt {
  const FirewallApplyReceipt({
    required this.transactionId,
    required this.revisionId,
    required this.appliedAt,
    required this.confirmDeadline,
    required this.remainingSecs,
    this.serverNow,
    this.autoRollbackArmed = true,
  });

  final String transactionId;
  final int revisionId;
  final String appliedAt;
  final String confirmDeadline;
  final int remainingSecs;
  final String? serverNow;
  final bool autoRollbackArmed;

  factory FirewallApplyReceipt.fromJson(Map<String, dynamic> json) {
    return FirewallApplyReceipt(
      transactionId: (json['transactionId'] ?? '').toString(),
      revisionId: parseIntOrNull(json['revisionId']) ?? 0,
      appliedAt: (json['appliedAt'] ?? '').toString(),
      confirmDeadline: (json['confirmDeadline'] ?? '').toString(),
      remainingSecs: parseIntOrNull(json['remainingSecs']) ?? 60,
      serverNow: json['serverNow']?.toString(),
      autoRollbackArmed: parseBool(json['autoRollbackArmed'], fallback: true),
    );
  }
}

/// Evento SSE `firewall:apply_progress`.
@immutable
class FirewallApplyProgressEvent {
  const FirewallApplyProgressEvent({
    required this.targetId,
    required this.transactionId,
    required this.stage,
    this.revisionId,
    this.confirmDeadline,
    this.remainingSecs,
    this.serverNow,
    this.message,
  });

  final int targetId;
  final String transactionId;

  /// `validating | backing_up | applying | pending_confirm | confirmed | rolled_back | failed`
  final String stage;
  final int? revisionId;
  final String? confirmDeadline;
  final int? remainingSecs;
  final String? serverNow;
  final String? message;

  factory FirewallApplyProgressEvent.fromJson(Map<String, dynamic> json) {
    return FirewallApplyProgressEvent(
      targetId: parseIntOrNull(json['targetId']) ?? 0,
      transactionId: (json['transactionId'] ?? '').toString(),
      stage: (json['stage'] ?? 'applying').toString(),
      revisionId: parseIntOrNull(json['revisionId']),
      confirmDeadline: json['confirmDeadline']?.toString(),
      remainingSecs: parseIntOrNull(json['remainingSecs']),
      serverNow: json['serverNow']?.toString(),
      message: json['message']?.toString(),
    );
  }
}

/// Resumo de revisão no histórico (`GET /api/firewall/targets/{id}/revisions`).
@immutable
class FirewallRevisionSummary {
  const FirewallRevisionSummary({
    required this.id,
    required this.targetId,
    required this.version,
    required this.status,
    this.changeNote,
    this.createdByName,
    this.appliedByName,
    this.createdAt,
    this.appliedAt,
    this.confirmedAt,
    this.rolledBackAt,
    this.addedCount = 0,
    this.modifiedCount = 0,
    this.removedCount = 0,
  });

  final int id;
  final int targetId;
  final int version;

  /// `draft | pending_confirm | applied | rolled_back | superseded | failed`
  final String status;
  final String? changeNote;
  final String? createdByName;
  final String? appliedByName;
  final String? createdAt;
  final String? appliedAt;
  final String? confirmedAt;
  final String? rolledBackAt;
  final int addedCount;
  final int modifiedCount;
  final int removedCount;

  factory FirewallRevisionSummary.fromJson(Map<String, dynamic> json) {
    final diff = json['diffSummary'] is Map
        ? asJsonMap(json['diffSummary'])
        : const <String, dynamic>{};
    return FirewallRevisionSummary(
      id: parseIntOrNull(json['id']) ?? 0,
      targetId: parseIntOrNull(json['targetId']) ?? 0,
      version: parseIntOrNull(json['version']) ?? 1,
      status: (json['status'] ?? 'draft').toString(),
      changeNote: json['changeNote']?.toString(),
      createdByName: json['createdByName']?.toString(),
      appliedByName: json['appliedByName']?.toString(),
      createdAt: json['createdAt']?.toString(),
      appliedAt: json['appliedAt']?.toString(),
      confirmedAt: json['confirmedAt']?.toString(),
      rolledBackAt: json['rolledBackAt']?.toString(),
      addedCount: parseIntOrNull(json['addedCount'] ?? diff['added']) ?? 0,
      modifiedCount:
          parseIntOrNull(json['modifiedCount'] ?? diff['modified']) ?? 0,
      removedCount:
          parseIntOrNull(json['removedCount'] ?? diff['removed']) ?? 0,
    );
  }
}

/// Detalhe completo de uma revisão (`GET /api/firewall/targets/{id}/revisions/{revId}`).
@immutable
class FirewallRevisionDetail {
  const FirewallRevisionDetail({
    required this.summary,
    required this.canonical,
    this.renderedArtifacts = const <RenderedFirewallArtifact>[],
  });

  final FirewallRevisionSummary summary;
  final CanonicalRuleset canonical;
  final List<RenderedFirewallArtifact> renderedArtifacts;

  factory FirewallRevisionDetail.fromJson(Map<String, dynamic> json) {
    final rawCanonical = json['canonical'] ?? json['canonicalJson'];
    return FirewallRevisionDetail(
      summary: FirewallRevisionSummary.fromJson(json),
      canonical: rawCanonical is Map
          ? CanonicalRuleset.fromJson(asJsonMap(rawCanonical))
          : const CanonicalRuleset(),
      renderedArtifacts: asJsonList(
        json['renderedArtifacts'],
        RenderedFirewallArtifact.fromJson,
      ),
    );
  }
}

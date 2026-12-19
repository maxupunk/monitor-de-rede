import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/core/models/agent_permission_models.dart';
import 'package:netmonitor_app/features/servers/models/agent_models.dart';
import 'package:netmonitor_app/features/servers/utils/status_visual.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

export 'package:netmonitor_app/features/core/models/agent_permission_models.dart';

InstallPolicyView defaultInstallPolicy() => InstallPolicyView(
  allow: allAgentPermissionKeys(),
  databaseTargets: defaultDatabaseTargets,
);

AgentPermissionMeta permissionMeta(String key) {
  for (final item in agentPermissionsCatalog) {
    if (item.key == key) return item;
  }
  return AgentPermissionMeta(
    key: key,
    label: key,
    description: '',
    sensitive: false,
  );
}

/// Por que a central recusa o agente e o que acontece em seguida (ADR 031);
/// `null` quando não há recusa a explicar.
String? agentRefusalMessage(AgentView agent) {
  final refusal = agent.refusal;
  if (refusal == null || agent.connected || agent.status == 'revoked') {
    return null;
  }
  final versions =
      'O agente fala o protocolo ${refusal.agentProtocol} e a central o '
      '${refusal.centralProtocol}, então a central recusa a conexão — a VPN '
      'pode continuar de pé.';
  if (!refusal.agentOlder) {
    return '$versions Atualize a central para a versão do agente.';
  }
  return '$versions O agente baixa a versão nova desta central e se '
      'reinicia sozinho na próxima tentativa de conexão. Se continuar '
      'recusado, a instalação é anterior à autoatualização: gere o código '
      'de instalação e rode o comando no servidor uma vez.';
}

SemanticTone permissionTone(String key) =>
    permissionMeta(key).sensitive ? SemanticTone.warning : SemanticTone.primary;

StatusVisual agentStatusVisual(AgentView agent) {
  if (agent.connected || agent.status == 'online') {
    return const StatusVisual(
      label: 'Conectado',
      tone: SemanticTone.success,
      icon: Icons.check_circle_outline,
    );
  }
  final refusal = agent.refusal;
  if (refusal != null && agent.status != 'revoked') {
    return StatusVisual(
      label: refusal.agentOlder
          ? 'Agente desatualizado'
          : 'Central desatualizada',
      tone: SemanticTone.warning,
      icon: Icons.system_update_alt,
    );
  }
  return switch (agent.status) {
    'pending' => const StatusVisual(
      label: 'Aguardando instalação',
      tone: SemanticTone.info,
      icon: Icons.hourglass_top,
    ),
    'revoked' => const StatusVisual(
      label: 'Revogado',
      tone: SemanticTone.secondary,
      icon: Icons.block,
    ),
    _ => const StatusVisual(
      label: 'Desconectado',
      tone: SemanticTone.error,
      icon: Icons.cloud_off,
    ),
  };
}

/// Formata a versão do agente sem duplicar o prefixo `v` quando já presente.
String formatAgentVersion(String version) {
  final trimmed = version.trim();
  if (trimmed.isEmpty) return '';
  return trimmed.startsWith('v') || trimmed.startsWith('V')
      ? trimmed
      : 'v$trimmed';
}

/// Visual semântico para o estado de um item no lote de atualização de agentes.
StatusVisual agentUpdateItemStatusVisual(String status) {
  return switch (status) {
    'updating' => const StatusVisual(
      label: 'Atualizando…',
      tone: SemanticTone.info,
      icon: Icons.sync,
    ),
    'done' => const StatusVisual(
      label: 'Atualizado',
      tone: SemanticTone.success,
      icon: Icons.check_circle_outline,
    ),
    'failed' => const StatusVisual(
      label: 'Falhou',
      tone: SemanticTone.error,
      icon: Icons.error_outline,
    ),
    'skipped' => const StatusVisual(
      label: 'Ignorado',
      tone: SemanticTone.secondary,
      icon: Icons.skip_next_outlined,
    ),
    _ => const StatusVisual(
      label: 'Pendente',
      tone: SemanticTone.secondary,
      icon: Icons.schedule,
    ),
  };
}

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

/// O que fazer com um servidor que já se conectou e está fora do ar; `null`
/// quando ele está conectado ou quando outro aviso já explica (recusa por
/// versão, instalação pendente, acesso revogado).
String? agentOfflineMessage(AgentView agent) {
  if (agent.connected ||
      agent.refusal != null ||
      agent.status == 'pending' ||
      agent.status == 'revoked') {
    return null;
  }
  const effect =
      'Docker, backups e deploys deste servidor ficam indisponíveis até ele '
      'voltar; o que está rodando nele não para.';
  if (agent.local) {
    return '$effect Confira se o container netmonitor-agent desta central '
        'está de pé (docker compose ps) e o log dele.';
  }
  if (agent.host.isWindows) {
    return '$effect Ele se reconecta sozinho. Se não voltar, confira o serviço '
        'NetMonitorAgent no Windows (Get-Service NetMonitorAgent) ou o log de '
        'eventos.';
  }
  return '$effect Ele se reconecta sozinho. Se não voltar, veja o log no '
      'servidor: journalctl -u netmonitor-agent ou docker logs '
      'netmonitor-agent.';
}

/// Visual semântico para o sistema operacional reportado pelo agente.
StatusVisual? agentOsVisual(String? os) {
  final normalized = (os ?? '').trim().toLowerCase();
  if (normalized == 'windows') {
    return const StatusVisual(
      label: 'Windows',
      tone: SemanticTone.info,
      icon: Icons.window_outlined,
    );
  }
  if (normalized == 'linux') {
    return const StatusVisual(
      label: 'Linux',
      tone: SemanticTone.primary,
      icon: Icons.terminal_outlined,
    );
  }
  if (normalized == 'macos' || normalized == 'darwin') {
    return const StatusVisual(
      label: 'macOS',
      tone: SemanticTone.secondary,
      icon: Icons.laptop_mac_outlined,
    );
  }
  return null;
}

SemanticTone permissionTone(String key) =>
    permissionMeta(key).sensitive ? SemanticTone.warning : SemanticTone.primary;

StatusVisual agentStatusVisual(AgentView agent) {
  if (agent.connected) {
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

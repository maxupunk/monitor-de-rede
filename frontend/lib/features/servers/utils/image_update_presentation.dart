import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/core/models/agent_permission_models.dart';
import 'package:netmonitor_app/features/servers/models/image_update_models.dart';
import 'package:netmonitor_app/features/servers/utils/status_visual.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Grupo visual de containers por projeto Compose (ou "Containers avulsos").
@immutable
class ImageUpdateContainerGroup {
  const ImageUpdateContainerGroup({
    required this.key,
    required this.label,
    required this.isComposeProject,
    required this.containers,
  });

  final String key;
  final String label;
  final bool isComposeProject;
  final List<ImageUpdateContainerView> containers;

  /// Com versão nova publicada — inclusive as bloqueadas (offline, protegido).
  List<ImageUpdateContainerView> get pendingUpdates =>
      pendingImageUpdates(containers);

  int get actionableUpdatesCount => actionableImageUpdates(containers).length;

  int get totalUpdatesCount => pendingUpdates.length;
}

/// Os candidatos de um lote: só quem tem versão nova. A prévia separa os que
/// serão aplicados dos bloqueados; os já atualizados nem entram.
List<ImageUpdateContainerView> pendingImageUpdates(
  Iterable<ImageUpdateContainerView> containers,
) => containers.where((c) => c.hasUpdate).toList(growable: false);

/// Os que o botão "Atualizar" aplica agora ([ImageUpdateContainerView.canApply]).
List<ImageUpdateContainerView> actionableImageUpdates(
  Iterable<ImageUpdateContainerView> containers,
) => containers.where((c) => c.canApply).toList(growable: false);

/// Por que parte das versões novas de um grupo não pode ser aplicada agora
/// (motivos distintos, do backend); `null` quando todas podem.
String? pendingBlockedSummary(Iterable<ImageUpdateContainerView> containers) {
  final reasons = <String>{for (final c in containers) ?c.pendingBlockedReason};
  return reasons.isEmpty ? null : reasons.join(' · ');
}

/// Ação que uma linha de verificação de imagem oferece.
enum ImageUpdateRowAction { update, addCredential, openDeploys }

/// O que uma linha mostra além do selo — decidido só em [planImageUpdateRow],
/// para seleção, botões e aviso nunca contradizerem o selo.
@immutable
class ImageUpdateRowPlan {
  const ImageUpdateRowPlan({
    required this.selectable,
    required this.actions,
    this.blockedNote,
  });

  /// Pode entrar num lote ("Atualizar selecionados").
  final bool selectable;
  final List<ImageUpdateRowAction> actions;

  /// "Atualização disponível" sem como aplicar agora: o motivo vai à vista.
  final String? blockedNote;

  bool offers(ImageUpdateRowAction action) => actions.contains(action);
}

ImageUpdateRowPlan planImageUpdateRow(
  ImageUpdateContainerView container, {
  required bool canAdmin,
  required bool runActive,
}) {
  final canApply = canAdmin && container.canApply;
  return ImageUpdateRowPlan(
    selectable: canApply,
    actions: <ImageUpdateRowAction>[
      if (container.status == 'managed_by_deploy')
        ImageUpdateRowAction.openDeploys,
      if (canAdmin && container.status == 'unauthorized')
        ImageUpdateRowAction.addCredential,
      if (canApply && !runActive) ImageUpdateRowAction.update,
    ],
    blockedNote: runActive ? null : container.pendingBlockedReason,
  );
}

/// Prévia determinística de um lote de atualização (incluídos em ordem vs excluídos).
@immutable
class ImageUpdateBatchPreview {
  const ImageUpdateBatchPreview({
    required this.included,
    required this.excluded,
  });

  final List<ImageUpdateContainerView> included;
  final List<({ImageUpdateContainerView container, String reason})> excluded;
}

/// Mapeamento de status de verificação de imagem → rótulo, cor semântica e ícone.
StatusVisual imageUpdateStatusMeta(String status) {
  return switch (status) {
    'update_available' => const StatusVisual(
      label: 'Atualização disponível',
      tone: SemanticTone.warning,
      icon: Icons.system_update_alt,
    ),
    'up_to_date' => const StatusVisual(
      label: 'Atualizada',
      tone: SemanticTone.success,
      icon: Icons.check_circle_outline,
    ),
    'unauthorized' => const StatusVisual(
      label: 'Exige credencial',
      tone: SemanticTone.error,
      icon: Icons.lock_outline,
    ),
    'unreachable' => const StatusVisual(
      label: 'Registry inacessível',
      tone: SemanticTone.error,
      icon: Icons.cloud_off_outlined,
    ),
    'not_found' => const StatusVisual(
      label: 'Tag não encontrada',
      tone: SemanticTone.warning,
      icon: Icons.search_off_outlined,
    ),
    'rate_limited' => const StatusVisual(
      label: 'Limite de consultas',
      tone: SemanticTone.warning,
      icon: Icons.hourglass_bottom,
    ),
    'local_only' => const StatusVisual(
      label: 'Compilada no servidor',
      tone: SemanticTone.secondary,
      icon: Icons.computer_outlined,
    ),
    'pinned' => const StatusVisual(
      label: 'Fixada por digest',
      tone: SemanticTone.secondary,
      icon: Icons.push_pin_outlined,
    ),
    'excluded' => const StatusVisual(
      label: 'Excluída',
      tone: SemanticTone.secondary,
      icon: Icons.block_outlined,
    ),
    'protected' => const StatusVisual(
      label: 'Protegido',
      tone: SemanticTone.info,
      icon: Icons.shield_outlined,
    ),
    'managed_by_deploy' => const StatusVisual(
      label: 'Deploy contínuo',
      tone: SemanticTone.info,
      icon: Icons.rocket_launch_outlined,
    ),
    'pending' => const StatusVisual(
      label: 'Não verificado',
      tone: SemanticTone.secondary,
      icon: Icons.schedule_outlined,
    ),
    _ => StatusVisual(
      label: status,
      tone: SemanticTone.secondary,
      icon: Icons.help_outline,
    ),
  };
}

/// Mapeamento de status de run de atualização de imagem.
StatusVisual imageUpdateRunStatusMeta(String status) {
  return switch (status) {
    'queued' => const StatusVisual(
      label: 'Na fila',
      tone: SemanticTone.info,
      icon: Icons.hourglass_top,
      live: true,
    ),
    'awaiting_approval' => const StatusVisual(
      label: 'Aguarda aprovação',
      tone: SemanticTone.warning,
      icon: Icons.pending_actions,
      live: true,
    ),
    'scheduled' => const StatusVisual(
      label: 'Agendado',
      tone: SemanticTone.info,
      icon: Icons.schedule,
      live: true,
    ),
    'running' => const StatusVisual(
      label: 'Atualizando',
      tone: SemanticTone.primary,
      icon: Icons.sync,
      live: true,
    ),
    'succeeded' => const StatusVisual(
      label: 'Atualizado',
      tone: SemanticTone.success,
      icon: Icons.check_circle_outline,
    ),
    'unchanged' => const StatusVisual(
      label: 'Sem alterações',
      tone: SemanticTone.secondary,
      icon: Icons.done_all,
    ),
    'rolled_back' => const StatusVisual(
      label: 'Voltou à versão anterior',
      tone: SemanticTone.warning,
      icon: Icons.settings_backup_restore,
    ),
    'failed' => const StatusVisual(
      label: 'Falhou',
      tone: SemanticTone.error,
      icon: Icons.error_outline,
    ),
    'cancelled' => const StatusVisual(
      label: 'Cancelado',
      tone: SemanticTone.secondary,
      icon: Icons.cancel_outlined,
    ),
    'superseded' => const StatusVisual(
      label: 'Substituído',
      tone: SemanticTone.secondary,
      icon: Icons.skip_next,
    ),
    _ => StatusVisual(
      label: status,
      tone: SemanticTone.secondary,
      icon: Icons.help_outline,
    ),
  };
}

String imageUpdateModeLabel(String mode) {
  return switch (mode) {
    'off' => 'Desativado',
    'notify' => 'Notificar',
    'auto_ci' => 'Automático (CI)',
    'auto' => 'Automático',
    _ => mode,
  };
}

String imageUpdateModeSourceLabel(String source) {
  return switch (source) {
    'host' => 'do servidor',
    'project' => 'do projeto',
    'container' => 'do container',
    'label' => 'da label',
    'default' => 'padrão',
    _ => source,
  };
}

/// Ex.: `"Notificar · do servidor"`.
String formatImageUpdateModeBadge(String mode, String source) =>
    '${imageUpdateModeLabel(mode)} · ${imageUpdateModeSourceLabel(source)}';

/// Formata o gatilho no histórico: ex. `"CI: acme/api@abc1234"`.
String imageUpdateTriggerLabel(ImageUpdateRunView run) {
  return switch (run.trigger) {
    'ci' => () {
      final repo = run.githubRepository?.trim() ?? '';
      final sha = run.commitSha?.trim() ?? '';
      final shortSha = sha.length > 7 ? sha.substring(0, 7) : sha;
      if (repo.isNotEmpty && shortSha.isNotEmpty) return 'CI: $repo@$shortSha';
      if (repo.isNotEmpty) return 'CI: $repo';
      return 'CI (GitHub Actions)';
    }(),
    'manual' =>
      run.requestedBy != null && run.requestedBy!.trim().isNotEmpty
          ? 'Manual · ${run.requestedBy}'
          : 'Manual',
    'schedule' => 'Agendado',
    'registry' => 'Registry interno',
    'revert' => 'Reversão',
    _ => run.trigger,
  };
}

/// Digest abreviado para exibição compacta (`sha256:abcdef123456...` → `abcdef123456`).
String shortImageDigest(String? digest) {
  if (digest == null) return '—';
  var clean = digest.trim();
  if (clean.isEmpty) return '—';
  final colon = clean.indexOf(':');
  if (colon >= 0 && colon + 1 < clean.length) {
    clean = clean.substring(colon + 1);
  }
  return clean.length > 12 ? clean.substring(0, 12) : clean;
}

/// Explicação contextual de tooltip para cada status ou bloqueio.
String imageUpdateStatusTooltip(ImageUpdateContainerView container) {
  if (container.blockedReason != null &&
      container.blockedReason!.trim().isNotEmpty) {
    return container.blockedReason!;
  }
  if (container.error != null && container.error!.trim().isNotEmpty) {
    return container.error!;
  }
  return switch (container.status) {
    'update_available' =>
      'Há um novo digest publicado no registry para esta tag.',
    'up_to_date' =>
      'O digest local corresponde ao digest mais recente no registry.',
    'local_only' =>
      'Imagem compilada neste servidor: não há registry onde conferir versão nova. Ela muda quando o projeto é compilado de novo.',
    'pinned' => 'Container fixado por digest imutável (@sha256).',
    'excluded' =>
      'Excluído pela label com.netmonitor.update=disabled ou política "Desativado".',
    'protected' =>
      'Protegido por com.netmonitor.protected=true: atualização automática e manual bloqueadas.',
    'managed_by_deploy' =>
      'Este projeto já é gerenciado por Deploy contínuo. Atualize-o na aba Deploys.',
    'unauthorized' =>
      'O registry só entrega esta imagem com login (imagem privada). Cadastre uma credencial de leitura — no GHCR, um token com read:packages.',
    'unreachable' =>
      'A central não conseguiu alcançar este registry (verifique rede ou insecureRegistries).',
    'rate_limited' =>
      'O registry limitou temporariamente novas consultas; nova tentativa automática em seguida.',
    'not_found' => 'A tag configurada não foi encontrada no registry.',
    _ => 'Aguardando a primeira verificação de imagem.',
  };
}

/// Monta a linha `AGENT_ALLOW=...` incluindo `update` para cópia rápida.
String buildAgentAllowUpdateLine(List<String> currentPolicy) =>
    buildAgentAllowLine(currentPolicy, 'update');

/// Agrupa containers por projeto Compose (ordem alfabética) + "Containers avulsos".
List<ImageUpdateContainerGroup> groupImageUpdateContainers(
  List<ImageUpdateContainerView> containers,
) {
  final byProject = <String, List<ImageUpdateContainerView>>{};
  final standalone = <ImageUpdateContainerView>[];

  for (final container in containers) {
    final project = container.project?.trim() ?? '';
    if (project.isEmpty) {
      standalone.add(container);
    } else {
      byProject
          .putIfAbsent(project, () => <ImageUpdateContainerView>[])
          .add(container);
    }
  }

  final projectNames = byProject.keys.toList()..sort();
  final groups = <ImageUpdateContainerGroup>[];

  for (final name in projectNames) {
    final items = List<ImageUpdateContainerView>.from(byProject[name]!)
      ..sort((a, b) => a.name.compareTo(b.name));
    groups.add(
      ImageUpdateContainerGroup(
        key: 'project:$name',
        label: name,
        isComposeProject: true,
        containers: List<ImageUpdateContainerView>.unmodifiable(items),
      ),
    );
  }

  if (standalone.isNotEmpty) {
    standalone.sort((a, b) => a.name.compareTo(b.name));
    groups.add(
      ImageUpdateContainerGroup(
        key: 'standalone',
        label: 'Containers avulsos',
        isComposeProject: false,
        containers: List<ImageUpdateContainerView>.unmodifiable(standalone),
      ),
    );
  }

  return List<ImageUpdateContainerGroup>.unmodifiable(groups);
}

/// Separa containers elegíveis em ordem de execução e containers excluídos com motivo.
///
/// O motivo do excluído é o do backend (`blockedReason`): servidor offline e
/// falta da permissão `update` já chegam distintos, sem regra paralela aqui.
ImageUpdateBatchPreview buildImageUpdateBatchPreview(
  List<ImageUpdateContainerView> candidates,
) {
  final included = <ImageUpdateContainerView>[];
  final excluded = <({ImageUpdateContainerView container, String reason})>[];

  for (final c in candidates) {
    if (!c.canApply) {
      excluded.add((container: c, reason: imageUpdateStatusTooltip(c)));
      continue;
    }
    included.add(c);
  }

  included.sort((a, b) {
    final projA = a.project ?? '\uFFFF';
    final projB = b.project ?? '\uFFFF';
    final pCmp = projA.compareTo(projB);
    if (pCmp != 0) return pCmp;
    return a.name.compareTo(b.name);
  });

  return ImageUpdateBatchPreview(
    included: List<ImageUpdateContainerView>.unmodifiable(included),
    excluded:
        List<
          ({ImageUpdateContainerView container, String reason})
        >.unmodifiable(excluded),
  );
}

/// Snippet padrão do GitHub Actions (OIDC) para acionar `/api/deploy-hooks/github/images` (§2.7).
String buildFallbackImageWorkflowSnippet({
  required String centralUrl,
  required String image,
}) {
  final url = centralUrl.trim().isNotEmpty
      ? centralUrl.trim().replaceFirst(RegExp(r'/+$'), '')
      : 'https://central.exemplo.com';
  final targetImage = image.trim().isNotEmpty
      ? image.trim()
      : 'ghcr.io/\${{ github.repository }}:latest';

  return '''  netmonitor-update:
    needs: build
    runs-on: ubuntu-latest
    if: github.event_name == 'push' || github.event_name == 'workflow_dispatch'
    permissions:
      id-token: write
      contents: read
    steps:
      - name: Atualizar containers no NetMonitor
        env:
          NETMONITOR_URL: \${{ vars.NETMONITOR_URL || '$url' }}
          IMAGE: $targetImage
          DIGEST: \${{ needs.build.outputs.digest }}
        run: |
          set -euo pipefail
          TOKEN=\$(curl -fsS -H "Authorization: bearer \$ACTIONS_ID_TOKEN_REQUEST_TOKEN" \\
            "\$ACTIONS_ID_TOKEN_REQUEST_URL&audience=netmonitor-deploy" | jq -r .value)
          BODY=\$(jq -n --arg image "\$IMAGE" --arg digest "\${DIGEST:-}" \\
            '{images: [{image: \$image} + (if \$digest == "" then {} else {digest: \$digest} end)]}')
          curl -fsS --retry 3 -X POST "\$NETMONITOR_URL/api/deploy-hooks/github/images" \\
            -H "Authorization: Bearer \$TOKEN" -H 'Content-Type: application/json' -d "\$BODY"''';
}

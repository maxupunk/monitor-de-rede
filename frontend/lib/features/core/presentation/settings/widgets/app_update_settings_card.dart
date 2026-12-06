import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/update/app_update_models.dart';
import 'package:netmonitor_app/core/update/app_update_provider.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Cartão de Configurações ("Sistema") para verificação e atualização do APK Android.
///
/// Oculto automaticamente na Web/PWA e em plataformas sem suporte nativo.
class AppUpdateSettingsCard extends ConsumerStatefulWidget {
  const AppUpdateSettingsCard({super.key});

  @override
  ConsumerState<AppUpdateSettingsCard> createState() =>
      _AppUpdateSettingsCardState();
}

class _AppUpdateSettingsCardState extends ConsumerState<AppUpdateSettingsCard> {
  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) {
        ref.read(appUpdateProvider.notifier).ensureLoaded();
      }
    });
  }

  ({String label, SemanticTone tone, IconData icon}) _statusBadge(
    AppUpdateState state,
  ) {
    final tag = state.availableRelease?.tagName;
    return switch (state.status) {
      AppUpdateStatus.checking => (
        label: 'Verificando...',
        tone: SemanticTone.info,
        icon: Icons.sync,
      ),
      AppUpdateStatus.upToDate => (
        label: 'Atualizado',
        tone: SemanticTone.success,
        icon: Icons.check_circle_outline,
      ),
      AppUpdateStatus.available => (
        label: tag != null ? 'Disponível: $tag' : 'Atualização disponível',
        tone: SemanticTone.primary,
        icon: Icons.new_releases_outlined,
      ),
      AppUpdateStatus.downloading => (
        label: state.downloadPercent != null
            ? 'Baixando (${state.downloadPercent}%)'
            : 'Baixando...',
        tone: SemanticTone.info,
        icon: Icons.downloading_outlined,
      ),
      AppUpdateStatus.verifying => (
        label: 'Verificando SHA-256...',
        tone: SemanticTone.info,
        icon: Icons.verified_user_outlined,
      ),
      AppUpdateStatus.awaitingPermission => (
        label: 'Permissão pendente',
        tone: SemanticTone.warning,
        icon: Icons.security_update_warning_outlined,
      ),
      AppUpdateStatus.readyToInstall => (
        label: 'Pronto para instalar',
        tone: SemanticTone.success,
        icon: Icons.install_mobile_outlined,
      ),
      AppUpdateStatus.error => (
        label: 'Erro na atualização',
        tone: SemanticTone.error,
        icon: Icons.error_outline,
      ),
      AppUpdateStatus.idle => (
        label: 'Não verificado',
        tone: SemanticTone.secondary,
        icon: Icons.info_outline,
      ),
    };
  }

  @override
  Widget build(BuildContext context) {
    final state = ref.watch(appUpdateProvider);
    if (!state.isSupported) return const SizedBox.shrink();

    final notifier = ref.read(appUpdateProvider.notifier);
    final badge = _statusBadge(state);

    return SectionCard(
      title: 'Atualização do aplicativo',
      subtitle:
          'Verificação automática de novas versões do APK via GitHub Releases',
      icon: Icons.system_update_outlined,
      trailing: SemanticChip(
        label: badge.label,
        tone: badge.tone,
        icon: badge.icon,
        compact: true,
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          KeyValueRow(
            label: 'Versão instalada',
            value: state.installedVersion?.displayLabel ?? '—',
          ),
          KeyValueRow(
            label: 'Última verificação',
            value: state.lastCheckedAt != null
                ? formatDateTime(state.lastCheckedAt)
                : 'Ainda não verificada',
          ),
          if (state.availableRelease != null)
            KeyValueRow(
              label: 'Nova versão disponível',
              value: state.availableRelease!.tagName,
            ),
          const SizedBox(height: 6),
          SwitchListTile(
            contentPadding: EdgeInsets.zero,
            value: state.autoCheckEnabled,
            title: const Text('Verificar automaticamente ao abrir'),
            subtitle: const Text(
              'Consulta silenciosa a cada 6 horas ao abrir ou retornar ao app.',
            ),
            onChanged: notifier.setAutoCheckEnabled,
          ),
          if (state.status == AppUpdateStatus.error &&
              state.errorMessage != null) ...<Widget>[
            const SizedBox(height: 8),
            NestedPanel(
              tone: SemanticTone.error,
              child: Text(state.errorMessage!),
            ),
          ],
          const SizedBox(height: 12),
          Wrap(
            spacing: 8,
            runSpacing: 8,
            children: <Widget>[
              OutlinedButton.icon(
                onPressed: state.isBusy
                    ? null
                    : () => notifier.checkForUpdates(manual: true),
                icon: const Icon(Icons.refresh, size: 18),
                label: const Text('Verificar agora'),
              ),
              if (state.hasUpdate)
                FilledButton.icon(
                  onPressed: () => showAppUpdateDialog(context),
                  icon: const Icon(Icons.system_update_outlined, size: 18),
                  label: const Text('Atualizar'),
                ),
            ],
          ),
        ],
      ),
    );
  }
}

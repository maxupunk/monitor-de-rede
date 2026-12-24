import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/update/app_update_models.dart';
import 'package:netmonitor_app/core/update/app_update_provider.dart';
import 'package:netmonitor_app/shared/widgets/app_update_dialog.dart';
import 'package:netmonitor_app/shared/widgets/update_notice_panel.dart';

/// Banner compacto exibido no topo do `AdaptiveAppShell` quando uma versão
/// mais nova do APK Android está disponível e não foi dispensada.
class AppUpdateBanner extends ConsumerWidget {
  const AppUpdateBanner({
    super.key,
    this.padding = const EdgeInsets.fromLTRB(16, 12, 16, 0),
  });

  final EdgeInsetsGeometry padding;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final state = ref.watch(appUpdateProvider);
    if (!state.shouldShowBanner) return const SizedBox.shrink();

    final release = state.availableRelease!;
    final headline = switch (state.status) {
      AppUpdateStatus.downloading =>
        state.downloadPercent != null
            ? 'Baixando atualização ${release.tagName} (${state.downloadPercent}%)...'
            : 'Baixando atualização ${release.tagName}...',
      AppUpdateStatus.verifying =>
        'Verificando integridade de ${release.tagName}...',
      AppUpdateStatus.awaitingPermission =>
        'Permissão pendente para instalar ${release.tagName}',
      AppUpdateStatus.readyToInstall =>
        'Atualização ${release.tagName} pronta para instalar',
      _ => 'Nova versão disponível: ${release.tagName}',
    };

    final primaryActionLabel = switch (state.status) {
      AppUpdateStatus.downloading ||
      AppUpdateStatus.verifying => 'Ver progresso',
      AppUpdateStatus.awaitingPermission => 'Permitir',
      AppUpdateStatus.readyToInstall => 'Instalar',
      _ => 'Atualizar',
    };

    return UpdateNoticePanel(
      padding: padding,
      icon: Icons.system_update_outlined,
      message: headline,
      actionLabel: primaryActionLabel,
      onAction: () => showAppUpdateDialog(context),
      onLater: state.isBusy
          ? null
          : () => ref.read(appUpdateProvider.notifier).dismissBanner(),
    );
  }
}

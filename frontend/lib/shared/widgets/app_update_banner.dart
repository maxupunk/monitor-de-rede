import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/update/app_update_models.dart';
import 'package:netmonitor_app/core/update/app_update_provider.dart';
import 'package:netmonitor_app/shared/widgets/app_update_dialog.dart';
import 'package:netmonitor_app/shared/widgets/nested_panel.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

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
    final colors = context.semanticColors.resolve(
      SemanticTone.primary,
      context.colorScheme,
    );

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

    return Padding(
      padding: padding,
      child: SizedBox(
        width: double.infinity,
        child: NestedPanel(
          tone: SemanticTone.primary,
          padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
          child: Wrap(
            alignment: WrapAlignment.spaceBetween,
            crossAxisAlignment: WrapCrossAlignment.center,
            spacing: 10,
            runSpacing: 8,
            children: <Widget>[
              Row(
                mainAxisSize: MainAxisSize.min,
                children: <Widget>[
                  Icon(
                    Icons.system_update_outlined,
                    size: 18,
                    color: colors.onContainer,
                  ),
                  const SizedBox(width: 10),
                  Flexible(
                    child: Text(
                      headline,
                      style: context.textTheme.bodySmall?.copyWith(
                        fontWeight: FontWeight.w700,
                        color: colors.onContainer,
                      ),
                    ),
                  ),
                ],
              ),
              Wrap(
                spacing: 6,
                runSpacing: 6,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: <Widget>[
                  FilledButton(
                    onPressed: () => showAppUpdateDialog(context),
                    style: FilledButton.styleFrom(
                      visualDensity: VisualDensity.compact,
                      padding: const EdgeInsets.symmetric(horizontal: 12),
                    ),
                    child: Text(primaryActionLabel),
                  ),
                  if (!state.isBusy)
                    TextButton(
                      onPressed: () =>
                          ref.read(appUpdateProvider.notifier).dismissBanner(),
                      style: TextButton.styleFrom(
                        foregroundColor: colors.onContainer,
                        visualDensity: VisualDensity.compact,
                        padding: const EdgeInsets.symmetric(horizontal: 8),
                      ),
                      child: const Text('Depois'),
                    ),
                ],
              ),
            ],
          ),
        ),
      ),
    );
  }
}

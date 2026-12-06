import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/update/app_update_models.dart';
import 'package:netmonitor_app/core/update/app_update_provider.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/shared/widgets/adaptive_form_sheet.dart';
import 'package:netmonitor_app/shared/widgets/app_markdown.dart';
import 'package:netmonitor_app/shared/widgets/nested_panel.dart';
import 'package:netmonitor_app/shared/widgets/semantic_chip.dart';
import 'package:netmonitor_app/theme/app_theme.dart';
import 'package:url_launcher/url_launcher.dart';

/// Abre a folha/diálogo adaptativo de atualização do aplicativo Android.
Future<void> showAppUpdateDialog(BuildContext context) {
  return showAdaptiveFormSheet<void>(
    context: context,
    title: 'Atualização do aplicativo',
    subtitle: 'NetMonitor para Android · GitHub Releases',
    maxWidth: 560,
    builder: (_) => const AppUpdateDialogBody(),
  );
}

/// Corpo reativo do diálogo de atualização (exposto para testes de widget).
class AppUpdateDialogBody extends ConsumerStatefulWidget {
  const AppUpdateDialogBody({super.key});

  @override
  ConsumerState<AppUpdateDialogBody> createState() =>
      _AppUpdateDialogBodyState();
}

class _AppUpdateDialogBodyState extends ConsumerState<AppUpdateDialogBody> {
  String? _linkError;

  Future<void> _openInGitHub(String rawUrl) async {
    final uri = Uri.tryParse(rawUrl);
    if (uri == null || (uri.scheme != 'https' && uri.scheme != 'http')) {
      return;
    }
    if (_linkError != null) {
      setState(() => _linkError = null);
    }
    var opened = false;
    try {
      opened = await launchUrl(uri, mode: LaunchMode.externalApplication);
    } catch (_) {
      opened = false;
    }
    if (!mounted) return;
    if (!opened) {
      setState(
        () => _linkError =
            'Não foi possível abrir a página da release no navegador.',
      );
    }
  }

  @override
  Widget build(BuildContext context) {
    final state = ref.watch(appUpdateProvider);
    final notifier = ref.read(appUpdateProvider.notifier);
    final release = state.availableRelease;

    if (release == null) {
      if (state.status == AppUpdateStatus.checking) {
        return Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: <Widget>[
            NestedPanel(
              tone: SemanticTone.info,
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: <Widget>[
                  Text(
                    'Verificando atualizações...',
                    style: context.textTheme.labelLarge?.copyWith(
                      fontWeight: FontWeight.w700,
                    ),
                  ),
                  const SizedBox(height: 8),
                  const LinearProgressIndicator(),
                ],
              ),
            ),
          ],
        );
      }

      return Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          NestedPanel(
            tone: state.status == AppUpdateStatus.error
                ? SemanticTone.error
                : SemanticTone.success,
            child: Text(
              state.status == AppUpdateStatus.error
                  ? (state.errorMessage ??
                        'Não foi possível verificar atualizações.')
                  : 'Você já está usando a versão mais recente do aplicativo.',
            ),
          ),
          const SizedBox(height: 14),
          Align(
            alignment: Alignment.centerRight,
            child: FilledButton.tonalIcon(
              onPressed: state.isBusy
                  ? null
                  : () => notifier.checkForUpdates(manual: true),
              icon: const Icon(Icons.refresh, size: 18),
              label: const Text('Verificar novamente'),
            ),
          ),
        ],
      );
    }

    final scheme = context.colorScheme;
    final warningColors = context.semanticColors.resolve(
      SemanticTone.warning,
      scheme,
    );
    final successColors = context.semanticColors.resolve(
      SemanticTone.success,
      scheme,
    );

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        Wrap(
          spacing: 8,
          runSpacing: 8,
          children: <Widget>[
            SemanticChip(
              label: 'Atual: ${state.installedVersion?.shortLabel ?? '—'}',
              tone: SemanticTone.secondary,
              icon: Icons.phone_android_outlined,
              compact: true,
            ),
            SemanticChip(
              label: 'Nova: ${release.tagName}',
              tone: SemanticTone.primary,
              icon: Icons.new_releases_outlined,
              compact: true,
            ),
            if (release.apkSizeBytes != null && release.apkSizeBytes! > 0)
              SemanticChip(
                label: formatBytes(release.apkSizeBytes),
                tone: SemanticTone.info,
                icon: Icons.download_outlined,
                compact: true,
              ),
            if (release.hasChecksumSource)
              const SemanticChip(
                label: 'SHA-256',
                tone: SemanticTone.success,
                icon: Icons.verified_user_outlined,
                compact: true,
              ),
          ],
        ),
        if (release.name.isNotEmpty &&
            release.name != release.tagName) ...<Widget>[
          const SizedBox(height: 12),
          Text(
            release.name,
            style: context.textTheme.titleSmall?.copyWith(
              fontWeight: FontWeight.w700,
              color: scheme.onSurface,
            ),
          ),
        ],
        if (release.body.trim().isNotEmpty) ...<Widget>[
          const SizedBox(height: 12),
          Text(
            'Notas da versão',
            style: context.textTheme.labelLarge?.copyWith(
              fontWeight: FontWeight.w700,
              color: scheme.onSurface,
            ),
          ),
          const SizedBox(height: 6),
          NestedPanel(
            padding: const EdgeInsets.all(12),
            child: ConstrainedBox(
              constraints: const BoxConstraints(maxHeight: 220),
              child: SingleChildScrollView(
                child: AppMarkdown(
                  data: release.body,
                  onTapLink: (text, href, title) {
                    if (href != null) _openInGitHub(href);
                  },
                ),
              ),
            ),
          ),
        ],
        if (state.status == AppUpdateStatus.downloading) ...<Widget>[
          const SizedBox(height: 14),
          NestedPanel(
            tone: SemanticTone.info,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: <Widget>[
                Row(
                  children: <Widget>[
                    Expanded(
                      child: Text(
                        'Baixando atualização...',
                        style: context.textTheme.labelLarge?.copyWith(
                          fontWeight: FontWeight.w700,
                        ),
                      ),
                    ),
                    if (state.downloadPercent != null)
                      Text(
                        '${state.downloadPercent}%',
                        style: context.textTheme.labelLarge?.copyWith(
                          fontWeight: FontWeight.w700,
                        ),
                      ),
                  ],
                ),
                const SizedBox(height: 8),
                LinearProgressIndicator(value: state.downloadProgress),
                const SizedBox(height: 6),
                Text(
                  state.totalBytes != null && state.totalBytes! > 0
                      ? '${formatBytes(state.receivedBytes)} de ${formatBytes(state.totalBytes)}'
                      : '${formatBytes(state.receivedBytes)} baixados',
                  style: context.textTheme.bodySmall,
                ),
              ],
            ),
          ),
        ] else if (state.status == AppUpdateStatus.verifying) ...<Widget>[
          const SizedBox(height: 14),
          NestedPanel(
            tone: SemanticTone.info,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: <Widget>[
                Text(
                  'Verificando integridade do arquivo (SHA-256)...',
                  style: context.textTheme.labelLarge?.copyWith(
                    fontWeight: FontWeight.w700,
                  ),
                ),
                const SizedBox(height: 8),
                const LinearProgressIndicator(),
              ],
            ),
          ),
        ] else if (state.status ==
            AppUpdateStatus.awaitingPermission) ...<Widget>[
          const SizedBox(height: 14),
          NestedPanel(
            tone: SemanticTone.warning,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Row(
                  children: <Widget>[
                    Icon(
                      Icons.security_update_warning_outlined,
                      size: 18,
                      color: warningColors.foreground,
                    ),
                    const SizedBox(width: 8),
                    Expanded(
                      child: Text(
                        'Permitir instalação de fontes desconhecidas',
                        style: context.textTheme.titleSmall?.copyWith(
                          fontWeight: FontWeight.w700,
                          color: warningColors.onContainer,
                        ),
                      ),
                    ),
                  ],
                ),
                const SizedBox(height: 6),
                Text(
                  'O Android exige sua permissão para instalar atualizações fora da loja. '
                  'Ative "Permitir desta fonte" nas configurações e volte para o aplicativo — '
                  'a instalação continuará automaticamente.',
                  style: context.textTheme.bodySmall?.copyWith(
                    color: warningColors.onContainer,
                  ),
                ),
              ],
            ),
          ),
        ] else if (state.status == AppUpdateStatus.readyToInstall) ...<Widget>[
          const SizedBox(height: 14),
          NestedPanel(
            tone: SemanticTone.success,
            child: Row(
              children: <Widget>[
                Icon(
                  Icons.check_circle_outline,
                  size: 18,
                  color: successColors.foreground,
                ),
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    'Atualização pronta. Se o instalador do Android não abriu automaticamente, '
                    'toque em "Instalar agora".',
                    style: context.textTheme.bodySmall?.copyWith(
                      color: successColors.onContainer,
                    ),
                  ),
                ),
              ],
            ),
          ),
        ] else if (state.status == AppUpdateStatus.error &&
            state.errorMessage != null) ...<Widget>[
          const SizedBox(height: 14),
          NestedPanel(
            tone: SemanticTone.error,
            child: Text(state.errorMessage!),
          ),
        ],
        if (_linkError != null) ...<Widget>[
          const SizedBox(height: 12),
          NestedPanel(
            tone: SemanticTone.warning,
            child: Text(
              _linkError!,
              style: context.textTheme.bodySmall?.copyWith(
                color: warningColors.onContainer,
              ),
            ),
          ),
        ],
        const SizedBox(height: 16),
        Wrap(
          alignment: WrapAlignment.end,
          spacing: 8,
          runSpacing: 8,
          children: <Widget>[
            if (release.htmlUrl.isNotEmpty)
              OutlinedButton.icon(
                onPressed: () => _openInGitHub(release.htmlUrl),
                icon: const Icon(Icons.open_in_new, size: 17),
                label: const Text('Abrir no GitHub'),
              ),
            if (state.status == AppUpdateStatus.downloading)
              OutlinedButton.icon(
                onPressed: notifier.cancelDownload,
                icon: const Icon(Icons.close, size: 17),
                label: const Text('Cancelar'),
              )
            else if (state.status == AppUpdateStatus.awaitingPermission)
              FilledButton.icon(
                onPressed: notifier.openUnknownSourcesSettings,
                icon: const Icon(Icons.settings_outlined, size: 18),
                label: const Text('Permitir instalação'),
              )
            else if (state.status == AppUpdateStatus.readyToInstall)
              FilledButton.icon(
                onPressed: notifier.installDownloadedApk,
                icon: const Icon(Icons.install_mobile_outlined, size: 18),
                label: const Text('Instalar agora'),
              )
            else if (state.status != AppUpdateStatus.verifying)
              FilledButton.icon(
                onPressed: state.isBusy
                    ? null
                    : notifier.startDownloadAndInstall,
                icon: const Icon(Icons.system_update_outlined, size: 18),
                label: Text(
                  state.status == AppUpdateStatus.error
                      ? 'Tentar novamente'
                      : 'Baixar e atualizar',
                ),
              ),
          ],
        ),
      ],
    );
  }
}

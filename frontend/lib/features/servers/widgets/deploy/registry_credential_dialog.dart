import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/features/servers/models/deploy_models.dart';
import 'package:netmonitor_app/features/servers/providers/deploys_provider.dart';
import 'package:netmonitor_app/features/servers/utils/registry_credentials.dart';
import 'package:netmonitor_app/features/servers/widgets/deploy/registry_credential_form.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// O atalho de uma imagem que o registry só entrega com login: a credencial
/// daquele registry, já preenchida, e mais nada.
///
/// Devolve a credencial salva (ou `null`, se fechado sem salvar). Ela vale
/// para todas as imagens do registry — quem chamou confere de novo.
Future<DeployCredentialView?> showRegistryCredentialDialog(
  BuildContext context, {
  required String registry,
  String? image,
}) {
  final host = normalizeRegistryHost(registry);
  return showAdaptiveFormSheet<DeployCredentialView>(
    context: context,
    title: 'Credencial do $host',
    subtitle: 'Para a central conferir e baixar as imagens privadas',
    maxWidth: 560,
    builder: (_) => _RegistryCredentialBody(registry: host, image: image),
  );
}

class _RegistryCredentialBody extends ConsumerStatefulWidget {
  const _RegistryCredentialBody({required this.registry, this.image});

  final String registry;
  final String? image;

  @override
  ConsumerState<_RegistryCredentialBody> createState() =>
      _RegistryCredentialBodyState();
}

class _RegistryCredentialBodyState
    extends ConsumerState<_RegistryCredentialBody> {
  @override
  void initState() {
    super.initState();
    // Fora da página de deploys as credenciais podem não ter sido lidas.
    Future<void>.microtask(() async {
      if (!mounted || ref.read(deploysProvider).overview != null) return;
      await ref.read(deploysProvider.notifier).fetchOverview();
    });
  }

  @override
  Widget build(BuildContext context) {
    final deploys = ref.watch(deploysProvider);
    if (deploys.overview == null) {
      return const Padding(
        padding: EdgeInsets.symmetric(vertical: 24),
        child: Center(child: CircularProgressIndicator()),
      );
    }
    final current = credentialForRegistry(deploys.credentials, widget.registry);
    final image = widget.image;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        Text(
          current == null
              ? 'O ${widget.registry} só entrega esta imagem com login. A '
                    'credencial vale para todas as imagens dele: ao salvar, a '
                    'central confere tudo de novo.'
              : 'O ${widget.registry} recusou a credencial "${current.name}" '
                    '(usuário ${current.username}). Cole um token novo para '
                    'substituí-la — vale para todas as imagens dele.',
          style: context.textTheme.bodyMedium,
        ),
        if (image != null && image.trim().isNotEmpty) ...<Widget>[
          const SizedBox(height: 6),
          SelectableText(
            image,
            style: context.textTheme.bodySmall?.copyWith(
              fontFamily: 'monospace',
              fontWeight: FontWeight.w600,
            ),
          ),
        ],
        const SizedBox(height: 14),
        RegistryCredentialForm(
          key: ValueKey<int?>(current?.id),
          initialRegistry: widget.registry,
          initialUsername: image == null ? null : registryNamespaceOf(image),
          replacing: current,
          lockRegistry: true,
          onSaved: (saved) => Navigator.of(context).pop(saved),
        ),
      ],
    );
  }
}

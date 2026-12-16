import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/external_link.dart';
import 'package:netmonitor_app/features/servers/models/deploy_models.dart';
import 'package:netmonitor_app/features/servers/providers/deploys_provider.dart';
import 'package:netmonitor_app/features/servers/utils/registry_credentials.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// O cadastro de uma credencial de registry — o mesmo nas Conexões e no
/// atalho de uma imagem que pediu login.
///
/// Uma credencial do mesmo registry e usuário é **substituída**, nunca
/// duplicada: a central só usa a primeira de cada registry, e a segunda
/// ficaria ali sem efeito. Com [replacing], substitui aquela.
class RegistryCredentialForm extends ConsumerStatefulWidget {
  const RegistryCredentialForm({
    super.key,
    this.initialRegistry = githubContainerRegistry,
    this.initialUsername,
    this.replacing,
    this.lockRegistry = false,
    this.onSaved,
  });

  final String initialRegistry;
  final String? initialUsername;
  final DeployCredentialView? replacing;

  /// O registry vem da imagem: não há o que escolher.
  final bool lockRegistry;
  final ValueChanged<DeployCredentialView>? onSaved;

  @override
  ConsumerState<RegistryCredentialForm> createState() =>
      _RegistryCredentialFormState();
}

class _RegistryCredentialFormState
    extends ConsumerState<RegistryCredentialForm> {
  late final TextEditingController _registryCtrl = TextEditingController(
    text: widget.initialRegistry,
  );
  late final TextEditingController _userCtrl = TextEditingController(
    text: widget.replacing?.username ?? widget.initialUsername ?? '',
  );
  final TextEditingController _secretCtrl = TextEditingController();
  bool _saving = false;
  String? _error;

  @override
  void dispose() {
    _registryCtrl.dispose();
    _userCtrl.dispose();
    _secretCtrl.dispose();
    super.dispose();
  }

  String get _registry {
    final typed = _registryCtrl.text.trim();
    return typed.isEmpty ? githubContainerRegistry : typed;
  }

  Future<void> _save() async {
    final username = _userCtrl.text.trim();
    if (username.isEmpty) {
      setState(() => _error = 'Informe o usuário dono do token.');
      return;
    }
    final target =
        widget.replacing ??
        credentialToReplace(
          ref.read(deploysProvider).credentials,
          registry: _registry,
          username: username,
        );
    if (target == null && _secretCtrl.text.trim().isEmpty) {
      setState(() => _error = 'Cole o token.');
      return;
    }
    // Nome dado pela tela acompanha o usuário; nome escolhido à mão fica.
    final keepName =
        target != null &&
        target.name !=
            defaultCredentialName(
              credentialRegistryHost(target),
              target.username,
            );
    setState(() {
      _saving = true;
      _error = null;
    });
    try {
      final saved = await ref
          .read(deploysProvider.notifier)
          .saveCredential(
            target?.id,
            DeployCredentialInput(
              name: keepName
                  ? target.name
                  : defaultCredentialName(_registry, username),
              registry: _registry,
              username: username,
              secret: _secretCtrl.text.trim(),
            ),
          );
      if (!mounted) return;
      _secretCtrl.clear();
      setState(() => _saving = false);
      widget.onSaved?.call(saved);
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _error = describeError(err, fallback: 'Erro ao salvar a credencial.');
        _saving = false;
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final registry = _registry;
    final creation = registryTokenCreation(registry);
    final replacing = widget.replacing != null;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        ResponsiveFieldRow(
          breakpoint: 480,
          spacing: 8,
          runSpacing: 8,
          children: <Widget>[
            if (!widget.lockRegistry)
              TextField(
                controller: _registryCtrl,
                onChanged: (_) => setState(() {}),
                decoration: const InputDecoration(
                  labelText: 'Registry',
                  hintText: githubContainerRegistry,
                  isDense: true,
                ),
              ),
            TextField(
              controller: _userCtrl,
              decoration: const InputDecoration(
                labelText: 'Usuário',
                isDense: true,
              ),
            ),
          ],
        ),
        const SizedBox(height: 8),
        TextField(
          controller: _secretCtrl,
          obscureText: true,
          autocorrect: false,
          enableSuggestions: false,
          onSubmitted: (_) {
            if (!_saving) _save();
          },
          decoration: InputDecoration(
            labelText: replacing ? 'Token novo' : 'Token',
            helperText: registryTokenHint(registry),
            helperMaxLines: 2,
            isDense: true,
          ),
        ),
        if (_error != null) ...<Widget>[
          const SizedBox(height: 10),
          NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
        ],
        const SizedBox(height: 10),
        Wrap(
          alignment: WrapAlignment.spaceBetween,
          crossAxisAlignment: WrapCrossAlignment.center,
          spacing: 8,
          runSpacing: 6,
          children: <Widget>[
            if (creation != null)
              TextButton.icon(
                onPressed: () => openExternalUrl(creation.url),
                icon: const Icon(Icons.open_in_new, size: 16),
                label: Text(creation.label),
              )
            else
              const SizedBox.shrink(),
            FilledButton.icon(
              onPressed: _saving ? null : _save,
              icon: _saving
                  ? const SizedBox(
                      width: 16,
                      height: 16,
                      child: CircularProgressIndicator(strokeWidth: 2),
                    )
                  : const Icon(Icons.key, size: 16),
              label: Text(replacing ? 'Substituir token' : 'Salvar credencial'),
            ),
          ],
        ),
      ],
    );
  }
}

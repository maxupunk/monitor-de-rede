import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/form_validators.dart';
import 'package:netmonitor_app/shared/widgets/adaptive_form_sheet.dart';
import 'package:netmonitor_app/shared/widgets/nested_panel.dart';
import 'package:netmonitor_app/shared/widgets/symmetrical_action_bar.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Abre a troca da própria senha (menu da conta).
Future<void> showChangePasswordSheet(BuildContext context) {
  return showAdaptiveFormSheet<void>(
    context: context,
    title: 'Trocar minha senha',
    subtitle: 'Você continua conectado aqui. Seus outros aparelhos vão sair.',
    maxWidth: 480,
    builder: (_) => const ChangePasswordSheetBody(),
  );
}

class ChangePasswordSheetBody extends ConsumerStatefulWidget {
  const ChangePasswordSheetBody({super.key});

  @override
  ConsumerState<ChangePasswordSheetBody> createState() =>
      _ChangePasswordSheetBodyState();
}

class _ChangePasswordSheetBodyState
    extends ConsumerState<ChangePasswordSheetBody> {
  final GlobalKey<FormState> _formKey = GlobalKey<FormState>();
  final TextEditingController _current = TextEditingController();
  final TextEditingController _next = TextEditingController();
  final TextEditingController _confirm = TextEditingController();
  bool _obscure = true;
  bool _saving = false;
  String? _error;

  /// O que a central recusou, no campo de que ela fala.
  String? _currentError;
  String? _nextError;

  @override
  void dispose() {
    _current.dispose();
    _next.dispose();
    _confirm.dispose();
    super.dispose();
  }

  Future<void> _submit() async {
    if (_saving || !_formKey.currentState!.validate()) return;
    setState(() {
      _saving = true;
      _error = null;
      _currentError = null;
      _nextError = null;
    });
    try {
      await ref
          .read(authProvider.notifier)
          .changePassword(
            currentPassword: _current.text,
            newPassword: _next.text,
          );
      if (!mounted) return;
      final messenger = ScaffoldMessenger.of(context);
      Navigator.of(context).pop();
      messenger.showSnackBar(
        const SnackBar(
          content: Text('Senha trocada. Seus outros aparelhos saíram.'),
        ),
      );
    } catch (err) {
      if (!mounted) return;
      final api = err is ApiException ? err : null;
      setState(() {
        _saving = false;
        _currentError = api?.fieldError('currentPassword');
        _nextError = api?.fieldError('newPassword');
        if (_currentError == null && _nextError == null) {
          _error = describeError(err);
        }
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    return AutofillGroup(
      child: Form(
        key: _formKey,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: <Widget>[
            if (_error != null) ...<Widget>[
              NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
              const SizedBox(height: 12),
            ],
            TextFormField(
              controller: _current,
              enabled: !_saving,
              obscureText: _obscure,
              textInputAction: TextInputAction.next,
              autofillHints: const <String>[AutofillHints.password],
              onChanged: (_) {
                if (_currentError != null) setState(() => _currentError = null);
              },
              decoration: InputDecoration(
                labelText: 'Senha atual',
                errorText: _currentError,
                prefixIcon: const Icon(Icons.lock_outline),
                suffixIcon: IconButton(
                  tooltip: _obscure ? 'Mostrar senhas' : 'Ocultar senhas',
                  icon: Icon(
                    _obscure
                        ? Icons.visibility_outlined
                        : Icons.visibility_off_outlined,
                  ),
                  onPressed: () => setState(() => _obscure = !_obscure),
                ),
              ),
              validator: (value) => value == null || value.isEmpty
                  ? 'Informe a sua senha atual.'
                  : null,
            ),
            const SizedBox(height: 12),
            TextFormField(
              controller: _next,
              enabled: !_saving,
              obscureText: _obscure,
              textInputAction: TextInputAction.next,
              autofillHints: const <String>[AutofillHints.newPassword],
              onChanged: (_) {
                if (_nextError != null) setState(() => _nextError = null);
              },
              decoration: InputDecoration(
                labelText: 'Senha nova',
                helperText: 'Ao menos 8 caracteres e uma letra maiúscula.',
                helperMaxLines: 2,
                errorText: _nextError,
                errorMaxLines: 2,
                prefixIcon: const Icon(Icons.lock_reset_outlined),
              ),
              validator: FormValidators.password(),
            ),
            const SizedBox(height: 12),
            TextFormField(
              controller: _confirm,
              enabled: !_saving,
              obscureText: _obscure,
              textInputAction: TextInputAction.done,
              autofillHints: const <String>[AutofillHints.newPassword],
              onFieldSubmitted: (_) => _submit(),
              decoration: const InputDecoration(
                labelText: 'Repita a senha nova',
                prefixIcon: Icon(Icons.lock_reset_outlined),
              ),
              validator: FormValidators.matches(
                () => _next.text,
                'As senhas não coincidem.',
              ),
            ),
            const SizedBox(height: 16),
            SymmetricalActionBar(
              children: <Widget>[
                OutlinedButton(
                  onPressed: _saving ? null : () => Navigator.of(context).pop(),
                  child: const Text('Cancelar'),
                ),
                FilledButton.icon(
                  onPressed: _saving ? null : _submit,
                  icon: _saving
                      ? const SizedBox.square(
                          dimension: 18,
                          child: CircularProgressIndicator(strokeWidth: 2),
                        )
                      : const Icon(Icons.check),
                  label: Text(_saving ? 'Trocando…' : 'Trocar senha'),
                ),
              ],
            ),
          ],
        ),
      ),
    );
  }
}

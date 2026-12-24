import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/ai/models/ai_models.dart';

/// O valor a mandar para a central: o que foi digitado, a máscara (manter a
/// chave gravada) ou vazio (sem chave).
String secretToSend(String typed, {required bool stored}) {
  final value = typed.trim();
  if (value.isNotEmpty) return value;
  return stored ? aiSecretMask : '';
}

/// Campo de chave de API. A chave gravada nunca volta da central: o campo fica
/// vazio e diz que há uma salva, em vez de mostrar asteriscos — que, com texto
/// colado no fim, virariam uma chave inválida.
class AiSecretKeyField extends StatefulWidget {
  const AiSecretKeyField({
    super.key,
    required this.controller,
    required this.label,
    required this.stored,
    required this.onRemove,
    this.unreadable = false,
    this.onChanged,
  });

  final TextEditingController controller;
  final String label;

  /// Há uma chave gravada na central.
  final bool stored;

  /// A chave gravada não abre com a chave de cifra atual da central.
  final bool unreadable;

  /// Esquece a chave gravada; vale ao salvar.
  final VoidCallback onRemove;
  final ValueChanged<String>? onChanged;

  @override
  State<AiSecretKeyField> createState() => _AiSecretKeyFieldState();
}

class _AiSecretKeyFieldState extends State<AiSecretKeyField> {
  bool _visible = false;

  @override
  Widget build(BuildContext context) {
    return TextField(
      controller: widget.controller,
      obscureText: !_visible,
      autocorrect: false,
      enableSuggestions: false,
      onChanged: widget.onChanged,
      decoration: InputDecoration(
        labelText: widget.label,
        helperText: widget.stored
            ? 'Chave salva na central. Digite outra para trocar.'
            : null,
        helperMaxLines: 2,
        errorText: widget.stored && widget.unreadable
            ? 'A central não consegue mais ler a chave salva. Digite a chave de novo e salve.'
            : null,
        errorMaxLines: 3,
        suffixIcon: Row(
          mainAxisSize: MainAxisSize.min,
          children: <Widget>[
            if (widget.stored)
              IconButton(
                tooltip: 'Remover a chave salva',
                icon: const Icon(Icons.key_off_outlined),
                onPressed: widget.onRemove,
              ),
            IconButton(
              tooltip: _visible ? 'Ocultar chave' : 'Mostrar chave digitada',
              icon: Icon(_visible ? Icons.visibility_off : Icons.visibility),
              onPressed: () => setState(() => _visible = !_visible),
            ),
          ],
        ),
      ),
    );
  }
}

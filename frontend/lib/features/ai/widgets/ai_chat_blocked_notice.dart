import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/areas/area_models.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/features/ai/providers/ai_providers.dart';
import 'package:netmonitor_app/features/ai/widgets/ai_conversation_actions.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Por que não dá para perguntar agora, ou nulo quando dá.
final aiChatBlockedProvider = Provider<({String reason, bool canConfigure})?>((
  ref,
) {
  final auth = ref.watch(authProvider);
  final enabled = ref.watch(
    aiSettingsProvider.select((state) => state.settings?.enabled),
  );
  if (enabled == false) {
    return auth.isAdmin
        ? (
            reason:
                'O Assistente IA está desativado. Ative-o nas configurações para conversar.',
            canConfigure: true,
          )
        : (
            reason:
                'O Assistente IA está desativado. Peça a um administrador para ativá-lo.',
            canConfigure: false,
          );
  }
  if (auth.user != null && !auth.canWriteIn(ProductArea.core)) {
    return (
      reason:
          'Seu perfil é somente leitura. Peça a um administrador o papel de operador para conversar com a IA.',
      canConfigure: false,
    );
  }
  return null;
});

/// Aviso no topo da conversa quando o chat não aceita perguntas.
class AiChatBlockedNotice extends ConsumerWidget {
  const AiChatBlockedNotice({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final blocked = ref.watch(aiChatBlockedProvider);
    if (blocked == null) return const SizedBox.shrink();
    return Padding(
      padding: const EdgeInsets.fromLTRB(16, 10, 16, 0),
      child: NestedPanel(
        tone: SemanticTone.warning,
        child: Wrap(
          spacing: 8,
          runSpacing: 6,
          alignment: WrapAlignment.spaceBetween,
          crossAxisAlignment: WrapCrossAlignment.center,
          children: <Widget>[
            Text(blocked.reason),
            if (blocked.canConfigure)
              TextButton(
                onPressed: () => goFromAiChat(context, '/settings?tab=ia'),
                child: const Text('Configurar'),
              ),
          ],
        ),
      ),
    );
  }
}

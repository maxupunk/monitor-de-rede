import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/notifications/notifications_service.dart';
import 'package:netmonitor_app/shared/widgets/update_notice_panel.dart';

/// Avisa quem voltou a entrar que "Sair" desligou os alertas deste aparelho, e
/// os religa com um toque. A permissão do navegador só é pedida nesse toque.
class PushRestoreBanner extends ConsumerWidget {
  const PushRestoreBanner({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final state = ref.watch(notificationsProvider);
    if (!state.canRestorePush) return const SizedBox.shrink();
    final notifier = ref.read(notificationsProvider.notifier);
    final busy = state.isSubscribing;
    return UpdateNoticePanel(
      icon: Icons.notifications_off_outlined,
      message: state.error != null
          ? 'Não foi possível religar os alertas: ${state.error}'
          : 'Os alertas neste aparelho foram desligados quando você saiu. '
                'Você também pode religar em Configurações.',
      actionLabel: busy ? 'Religando...' : 'Religar',
      onAction: busy ? null : notifier.subscribeToWebPush,
      onLater: busy ? null : notifier.dismissRestoreOffer,
    );
  }
}

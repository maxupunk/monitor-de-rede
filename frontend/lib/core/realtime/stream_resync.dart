import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';

int _lossesOf(RealtimeState state) => state.losses;

void Function(int?, int) _onLoss(VoidCallback reread) => (previous, next) {
  if (previous != null && next > previous) reread();
};

/// O que o stream perdeu não é reenviado: quem guarda estado ao vivo o relê
/// **uma vez** quando a conexão volta de uma queda e quando a central avisa que
/// descartou eventos desta aba (`stream:resync`). Nunca enquanto ele está caído
/// (AGENTS.md §9), nem quando a tela só trocou os interesses do stream.
///
/// Para o `build` de um provider.
void onSseReconnected(Ref ref, VoidCallback reread) =>
    ref.listen(sseServiceProvider.select(_lossesOf), _onLoss(reread));

/// Como [onSseReconnected], para o `build` de uma tela.
void listenStreamReconnect(WidgetRef ref, VoidCallback reread) =>
    ref.listen(sseServiceProvider.select(_lossesOf), _onLoss(reread));

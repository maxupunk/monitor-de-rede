import 'dart:async';

/// Espera o usuário parar de digitar antes de agir: só a última ação pedida
/// dentro de [delay] acontece.
class Debouncer {
  Debouncer([this.delay = const Duration(milliseconds: 350)]);

  final Duration delay;
  Timer? _timer;

  void run(void Function() action) {
    _timer?.cancel();
    _timer = Timer(delay, action);
  }

  void cancel() {
    _timer?.cancel();
    _timer = null;
  }
}

import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';

/// O conteúdo de um card só aparece depois da primeira leitura: antes dela,
/// "nenhum" e "tudo certo" seriam palpite. Uma falha posterior fica visível
/// acima do que já estava na tela.
class DashboardDataGate extends StatelessWidget {
  const DashboardDataGate({
    super.key,
    required this.loaded,
    required this.error,
    required this.onRetry,
    required this.builder,
  });

  final bool loaded;
  final String? error;
  final VoidCallback onRetry;
  final WidgetBuilder builder;

  @override
  Widget build(BuildContext context) {
    final failure = error;
    if (failure == null) {
      return loaded ? builder(context) : const LoadingStateView();
    }
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        InlineErrorPanel(message: failure, onRetry: onRetry),
        if (loaded) ...<Widget>[const SizedBox(height: 10), builder(context)],
      ],
    );
  }
}

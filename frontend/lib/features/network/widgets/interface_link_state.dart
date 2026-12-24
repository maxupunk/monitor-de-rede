import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/network/models/device_models.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Texto e cor do estado de uma porta, iguais em todas as telas.
extension InterfaceLinkStatePresentation on InterfaceLinkState {
  String get label => switch (this) {
    InterfaceLinkState.up => 'UP',
    InterfaceLinkState.noLink => 'Sem link',
    InterfaceLinkState.disabled => 'Desligada',
    InterfaceLinkState.unknown => 'Desconhecida',
  };

  SemanticTone get tone => switch (this) {
    InterfaceLinkState.up => SemanticTone.success,
    InterfaceLinkState.noLink => SemanticTone.error,
    InterfaceLinkState.disabled => SemanticTone.info,
    InterfaceLinkState.unknown => SemanticTone.secondary,
  };
}

/// O estado da porta com o ponto colorido, para listas.
class InterfaceLinkIndicator extends StatelessWidget {
  const InterfaceLinkIndicator({super.key, required this.state});

  final InterfaceLinkState state;

  @override
  Widget build(BuildContext context) {
    final indicator = StatusIndicator(
      label: state.label,
      tone: state.tone,
      compact: true,
    );
    if (state != InterfaceLinkState.disabled) return indicator;
    return Tooltip(
      message:
          'Desligada de propósito no equipamento: não gera alerta de queda.',
      child: indicator,
    );
  }
}

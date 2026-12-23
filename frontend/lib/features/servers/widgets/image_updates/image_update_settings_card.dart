import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/areas/area_models.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/features/servers/models/image_update_models.dart';
import 'package:netmonitor_app/features/servers/providers/image_updates_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Card em Configurações › Servidores para o verificador de imagens Docker (§7).
class ImageUpdateSettingsCard extends ConsumerStatefulWidget {
  const ImageUpdateSettingsCard({super.key});

  @override
  ConsumerState<ImageUpdateSettingsCard> createState() =>
      _ImageUpdateSettingsCardState();
}

class _ImageUpdateSettingsCardState
    extends ConsumerState<ImageUpdateSettingsCard> {
  final TextEditingController _intervalCtrl = TextEditingController(text: '6');
  final TextEditingController _budgetCtrl = TextEditingController(text: '100');
  final TextEditingController _internalHostsCtrl = TextEditingController();
  final TextEditingController _insecureCtrl = TextEditingController();

  bool _enabled = true;
  String _defaultMode = 'notify';
  bool _notifyChannels = true;
  bool _notifyAutoSuccess = false;
  bool _hydrated = false;
  String? _loadError;
  bool _saving = false;
  String? _feedback;
  SemanticTone _feedbackTone = SemanticTone.success;

  static const List<String> _allowedModes = <String>[
    'off',
    'notify',
    'auto_ci',
    'auto',
  ];

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addPostFrameCallback((_) => _load());
  }

  /// Sem o que está gravado o formulário não abre: salvar gravaria o padrão
  /// por cima.
  Future<void> _load() async {
    if (!mounted) return;
    setState(() => _loadError = null);
    try {
      final settings = await ref
          .read(imageUpdatesProvider.notifier)
          .fetchSettings();
      if (mounted) _applyToControllers(settings);
    } catch (err) {
      if (!mounted) return;
      setState(
        () => _loadError = describeError(
          err,
          fallback: 'Não foi possível carregar as configurações.',
        ),
      );
    }
  }

  void _applyToControllers(ImageUpdateSettings s) {
    setState(() {
      _enabled = s.enabled;
      _intervalCtrl.text = '${s.intervalHours}';
      _defaultMode = _allowedModes.contains(s.defaultMode)
          ? s.defaultMode
          : 'notify';
      _notifyChannels = s.notifyChannels;
      _notifyAutoSuccess = s.notifyAutoSuccess;
      _internalHostsCtrl.text = s.internalRegistryHosts.join(', ');
      _insecureCtrl.text = s.insecureRegistries.join(', ');
      _budgetCtrl.text = '${s.dockerHubBudget}';
      _hydrated = true;
    });
  }

  @override
  void dispose() {
    _intervalCtrl.dispose();
    _budgetCtrl.dispose();
    _internalHostsCtrl.dispose();
    _insecureCtrl.dispose();
    super.dispose();
  }

  List<String> _splitCsv(String raw) => raw
      .split(',')
      .map((s) => s.trim())
      .where((s) => s.isNotEmpty)
      .toList(growable: false);

  Future<void> _save() async {
    final interval = int.tryParse(_intervalCtrl.text.trim());
    if (interval == null || interval < 1 || interval > 168) {
      setState(() {
        _feedback = 'Informe um intervalo entre 1 e 168 horas.';
        _feedbackTone = SemanticTone.error;
      });
      return;
    }
    final budget = int.tryParse(_budgetCtrl.text.trim());
    if (budget == null || budget < 1) {
      setState(() {
        _feedback = 'Informe um orçamento válido para o Docker Hub (>= 1).';
        _feedbackTone = SemanticTone.error;
      });
      return;
    }

    setState(() {
      _saving = true;
      _feedback = null;
    });
    try {
      final saved = await ref
          .read(imageUpdatesProvider.notifier)
          .saveSettings(
            ImageUpdateSettings(
              enabled: _enabled,
              intervalHours: interval,
              defaultMode: _defaultMode,
              notifyChannels: _notifyChannels,
              notifyAutoSuccess: _notifyAutoSuccess,
              internalRegistryHosts: _splitCsv(_internalHostsCtrl.text),
              insecureRegistries: _splitCsv(_insecureCtrl.text),
              dockerHubBudget: budget,
            ),
          );
      if (!mounted) return;
      _applyToControllers(saved);
      setState(() {
        _saving = false;
        _feedback = 'Configurações de atualização de imagens salvas.';
        _feedbackTone = SemanticTone.success;
      });
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _saving = false;
        _feedback = describeError(
          err,
          fallback: 'Erro ao salvar configurações.',
        );
        _feedbackTone = SemanticTone.error;
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final canAdmin =
        ref.watch(authProvider).roleIn(ProductArea.servers) == UserRole.admin;
    final safeMode = _allowedModes.contains(_defaultMode)
        ? _defaultMode
        : 'notify';

    return SectionCard(
      title: 'Verificação de imagens Docker',
      subtitle:
          'Consulta periódica de digests (HEAD) na central com cache e orçamento por registry.',
      icon: Icons.system_update_alt,
      child: !_hydrated
          ? (_loadError != null
                ? InlineErrorPanel(message: _loadError!, onRetry: _load)
                : const LoadingStateView(
                    message: 'Carregando as configurações...',
                  ))
          : Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: <Widget>[
                SwitchListTile(
                  contentPadding: EdgeInsets.zero,
                  value: _enabled,
                  title: const Text('Ativar verificação periódica'),
                  subtitle: const Text(
                    'Confere novas versões das imagens em execução nos agentes conectados.',
                  ),
                  onChanged: canAdmin
                      ? (v) => setState(() => _enabled = v)
                      : null,
                ),
                const SizedBox(height: 8),
                ResponsiveFieldRow(
                  breakpoint: 480,
                  spacing: 10,
                  runSpacing: 10,
                  children: <Widget>[
                    TextField(
                      controller: _intervalCtrl,
                      enabled: canAdmin,
                      keyboardType: TextInputType.number,
                      decoration: const InputDecoration(
                        labelText: 'Intervalo (horas, 1–168)',
                      ),
                    ),
                    AppDropdownFormField<String>(
                      key: ValueKey<String>(safeMode),
                      initialValue: safeMode,
                      decoration: const InputDecoration(
                        labelText: 'Modo padrão',
                      ),
                      items: const <DropdownMenuItem<String>>[
                        DropdownMenuItem<String>(
                          value: 'notify',
                          child: Text('Notificar'),
                        ),
                        DropdownMenuItem<String>(
                          value: 'off',
                          child: Text('Desativado'),
                        ),
                        DropdownMenuItem<String>(
                          value: 'auto_ci',
                          child: Text('Automático (CI)'),
                        ),
                        DropdownMenuItem<String>(
                          value: 'auto',
                          child: Text('Automático agendado'),
                        ),
                      ],
                      onChanged: canAdmin
                          ? (v) {
                              if (v != null) setState(() => _defaultMode = v);
                            }
                          : null,
                    ),
                  ],
                ),
                const SizedBox(height: 10),
                SwitchListTile(
                  contentPadding: EdgeInsets.zero,
                  value: _notifyChannels,
                  title: const Text('Notificar quando houver atualizações'),
                  subtitle: const Text(
                    'Envia um resumo por servidor a cada digest novo encontrado.',
                  ),
                  onChanged: canAdmin
                      ? (v) => setState(() => _notifyChannels = v)
                      : null,
                ),
                SwitchListTile(
                  contentPadding: EdgeInsets.zero,
                  value: _notifyAutoSuccess,
                  title: const Text(
                    'Notificar sucesso de atualizações automáticas',
                  ),
                  subtitle: const Text(
                    'Falhas, rollbacks e aprovações pendentes são sempre notificados.',
                  ),
                  onChanged: canAdmin
                      ? (v) => setState(() => _notifyAutoSuccess = v)
                      : null,
                ),
                const SizedBox(height: 8),
                TextField(
                  controller: _internalHostsCtrl,
                  enabled: canAdmin,
                  decoration: const InputDecoration(
                    labelText:
                        'Hosts do registry interno (separados por vírgula)',
                    hintText: 'monitor.exemplo.com, 10.8.0.1:8080',
                  ),
                ),
                const SizedBox(height: 10),
                ResponsiveFieldRow(
                  breakpoint: 480,
                  spacing: 10,
                  runSpacing: 10,
                  children: <Widget>[
                    TextField(
                      controller: _insecureCtrl,
                      enabled: canAdmin,
                      decoration: const InputDecoration(
                        labelText: 'Registries HTTP (inseguros)',
                        hintText: '192.168.10.5:5000',
                      ),
                    ),
                    TextField(
                      controller: _budgetCtrl,
                      enabled: canAdmin,
                      keyboardType: TextInputType.number,
                      decoration: const InputDecoration(
                        labelText: 'Orçamento Docker Hub / ciclo',
                      ),
                    ),
                  ],
                ),
                if (_feedback != null) ...<Widget>[
                  const SizedBox(height: 10),
                  NestedPanel(tone: _feedbackTone, child: Text(_feedback!)),
                ],
                if (canAdmin) ...<Widget>[
                  const SizedBox(height: 14),
                  Align(
                    alignment: Alignment.centerRight,
                    child: FilledButton.icon(
                      onPressed: _saving ? null : _save,
                      icon: const Icon(Icons.save_outlined, size: 18),
                      label: Text(_saving ? 'Salvando…' : 'Salvar'),
                    ),
                  ),
                ],
              ],
            ),
    );
  }
}

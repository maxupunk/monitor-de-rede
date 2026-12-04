import 'dart:convert';

import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/core/utils/plugin_presentation.dart';
import 'package:netmonitor_app/features/plugins/models/plugin_models.dart';
import 'package:netmonitor_app/features/plugins/utils/plugin_settings_logic.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Renderizador de saída estruturada de plugins (`PluginOutput.vue` + `PluginReport.vue`).
/// Suporta `report`, `table`, `kv`, `json`, `text` e todos os 10 formatos via `plugin_presentation.dart`.
class PluginOutputView extends StatelessWidget {
  const PluginOutputView({
    super.key,
    required this.output,
    this.kind,
    this.labels = const <String, String>{},
    this.formats = const <String, String>{},
    this.order = const <String>[],
  });

  final Object? output;
  final String? kind;

  /// Como chamar cada campo (os `labels` da ação ou da ação de frota).
  final Map<String, String> labels;

  /// Formato de cada campo (`state`, `bytes`, `datetime`…).
  final Map<String, String> formats;

  /// A ordem dos campos; os que não estão nela vêm depois, como vieram.
  final List<String> order;

  String _label(String key) => humanizePluginFieldKey(key, labels: labels);

  /// O valor de um campo como a tela o mostra.
  String _value(String key, Object? value) {
    final format = formats[key];
    if (format != null) return formatPluginOutputValue(value, format);
    if (value is bool) return value ? 'Sim' : 'Não';
    return value?.toString() ?? '—';
  }

  bool _isState(String key) =>
      key == 'status' || key == 'state' || formats[key] == 'state';

  /// As chaves na ordem pedida.
  List<String> _ordered(Iterable<String> keys) {
    final all = keys.toList(growable: false);
    return <String>[
      for (final key in order)
        if (all.contains(key)) key,
      for (final key in all)
        if (!order.contains(key)) key,
    ];
  }

  @override
  Widget build(BuildContext context) {
    if (output == null) {
      return Text(
        'Sem saída registrada.',
        style: context.textTheme.bodySmall?.copyWith(
          color: context.colorScheme.onSurfaceVariant,
        ),
      );
    }

    if (kind == 'text' || output is String) {
      return CodeViewer(
        title: 'Saída',
        code: output.toString(),
        maxHeight: 280,
      );
    }

    if (kind == 'json') {
      final formatted = const JsonEncoder.withIndent('  ').convert(output);
      return CodeViewer(title: 'JSON', code: formatted, maxHeight: 280);
    }

    if (output is List) {
      return _buildTable(context, output as List<dynamic>);
    }

    if (output is Map) {
      final map = Map<String, dynamic>.from(output as Map);
      return _buildReport(context, map);
    }

    return Text(output.toString());
  }

  Widget _buildReport(BuildContext context, Map<String, dynamic> map) {
    final visibleEntries = _ordered(map.keys)
        .where(
          (key) =>
              !key.startsWith('_') && key != 'settings_patch' && key != 'next',
        )
        .map((key) => MapEntry<String, dynamic>(key, map[key]))
        .toList(growable: false);

    final cardRaw = map['_card'];
    final cardMap = cardRaw is Map ? Map<String, dynamic>.from(cardRaw) : null;

    final scalars = <MapEntry<String, dynamic>>[];
    final tables = <MapEntry<String, List<dynamic>>>[];
    final texts = <MapEntry<String, String>>[];

    for (final entry in visibleEntries) {
      final val = entry.value;
      if (val is List) {
        tables.add(MapEntry<String, List<dynamic>>(entry.key, val));
      } else if (val is String && val.length > 80) {
        texts.add(MapEntry<String, String>(entry.key, val));
      } else if (val is! Map) {
        scalars.add(entry);
      }
    }

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (cardMap != null && cardMap.isNotEmpty) ...<Widget>[
          Wrap(
            spacing: 8,
            runSpacing: 8,
            children: cardMap.entries
                .map((e) {
                  return SemanticChip(
                    label: '${humanizePluginFieldKey(e.key)}: ${e.value}',
                    tone: SemanticTone.plugin,
                    compact: true,
                  );
                })
                .toList(growable: false),
          ),
          const SizedBox(height: 10),
        ],
        if (scalars.isNotEmpty) ...<Widget>[
          NestedPanel(
            child: Column(
              children: scalars
                  .map((e) {
                    final isState = _isState(e.key);
                    return KeyValueRow(
                      label: _label(e.key),
                      value: isState
                          ? pluginStateLabel(e.value)
                          : _value(e.key, e.value),
                      trailing: isState
                          ? SemanticChip(
                              label: pluginStateLabel(e.value),
                              tone: pluginStateTone(e.value),
                              compact: true,
                            )
                          : null,
                    );
                  })
                  .toList(growable: false),
            ),
          ),
          const SizedBox(height: 10),
        ],
        for (final tbl in tables) ...<Widget>[
          Text(
            _label(tbl.key),
            style: context.textTheme.titleSmall?.copyWith(
              fontWeight: FontWeight.w700,
            ),
          ),
          const SizedBox(height: 6),
          _buildTable(context, tbl.value),
          const SizedBox(height: 10),
        ],
        for (final txt in texts) ...<Widget>[
          CodeViewer(title: _label(txt.key), code: txt.value, maxHeight: 220),
          const SizedBox(height: 10),
        ],
      ],
    );
  }

  Widget _buildTable(BuildContext context, List<dynamic> rows) {
    if (rows.isEmpty) {
      return Text(
        'Lista vazia.',
        style: context.textTheme.bodySmall?.copyWith(
          color: context.colorScheme.onSurfaceVariant,
        ),
      );
    }
    if (rows.first is! Map) {
      return CodeViewer(
        title: 'Linhas (${rows.length})',
        code: rows.map((e) => e.toString()).join('\n'),
        maxHeight: 220,
      );
    }
    final maps = rows
        .whereType<Map>()
        .map((m) => Map<String, dynamic>.from(m))
        .toList(growable: false);
    final cols = _ordered(
      maps.expand((row) => row.keys).toSet(),
    ).where((k) => !k.startsWith('_')).take(8).toList(growable: false);

    return SingleChildScrollView(
      scrollDirection: Axis.horizontal,
      child: DataTable(
        columns: cols
            .map((c) => DataColumn(label: Text(_label(c))))
            .toList(growable: false),
        rows: maps
            .map((row) {
              return DataRow(
                cells: cols
                    .map((c) {
                      final val = row[c];
                      if (_isState(c)) {
                        return DataCell(
                          SemanticChip(
                            label: pluginStateLabel(val),
                            tone: pluginStateTone(val),
                            compact: true,
                          ),
                        );
                      }
                      return DataCell(Text(_value(c, val)));
                    })
                    .toList(growable: false),
              );
            })
            .toList(growable: false),
      ),
    );
  }
}

/// Linha do tempo de transcrição de uma execução (`PluginTranscript.vue`).
class PluginTranscriptView extends StatelessWidget {
  const PluginTranscriptView({super.key, required this.entries});

  final List<TranscriptEntry> entries;

  @override
  Widget build(BuildContext context) {
    if (entries.isEmpty) {
      return Text(
        'Sem acessos registrados nesta execução.',
        style: context.textTheme.bodySmall?.copyWith(
          color: context.colorScheme.onSurfaceVariant,
        ),
      );
    }

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: entries
          .map((entry) {
            final tone = switch (entry.kind) {
              'denied' || 'error' => SemanticTone.error,
              'ssh' || 'telnet' || 'http' => SemanticTone.plugin,
              _ => SemanticTone.info,
            };
            return Padding(
              padding: const EdgeInsets.only(bottom: 8),
              child: NestedPanel(
                tone: entry.ok ? null : SemanticTone.error,
                padding: const EdgeInsets.all(10),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    Row(
                      children: <Widget>[
                        SemanticChip(
                          label: entry.kind.toUpperCase(),
                          tone: tone,
                          compact: true,
                        ),
                        const Spacer(),
                        Text(
                          formatElapsedMs(entry.durationMs),
                          style: context.textTheme.labelSmall?.copyWith(
                            color: context.colorScheme.onSurfaceVariant,
                          ),
                        ),
                      ],
                    ),
                    const SizedBox(height: 6),
                    SelectableText(
                      entry.request,
                      style: const TextStyle(
                        fontFamily: 'monospace',
                        fontSize: 12,
                      ),
                    ),
                    if (entry.response != null &&
                        entry.response!.trim().isNotEmpty) ...<Widget>[
                      const Divider(height: 12),
                      SelectableText(
                        entry.response!,
                        style: TextStyle(
                          fontFamily: 'monospace',
                          fontSize: 11.5,
                          color: context.colorScheme.onSurfaceVariant,
                        ),
                      ),
                    ],
                  ],
                ),
              ),
            );
          })
          .toList(growable: false),
    );
  }
}

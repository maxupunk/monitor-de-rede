import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/utils/provider_retry.dart';
import 'package:netmonitor_app/features/core/models/settings_models.dart';

/// Os prazos de guarda do histórico (`/api/settings/history-retention`), lidos
/// de novo a cada abertura da tela.
class HistoryRetentionNotifier extends AsyncNotifier<HistoryRetention> {
  static const String _path = '/settings/history-retention';

  @override
  Future<HistoryRetention> build() async => HistoryRetention.fromJson(
    await ref.watch(apiClientProvider).get<Map<String, dynamic>>(_path),
  );

  /// Grava os dois prazos. A recusa da central sobe para quem chamou.
  Future<void> save({
    required int monitorHourlyDays,
    required int logTemplatesDays,
  }) async {
    final raw = await ref
        .read(apiClientProvider)
        .put<Map<String, dynamic>>(
          _path,
          data: <String, dynamic>{
            'monitorHourlyDays': monitorHourlyDays,
            'logTemplatesDays': logTemplatesDays,
          },
        );
    state = AsyncData<HistoryRetention>(HistoryRetention.fromJson(raw));
  }
}

final historyRetentionProvider =
    AsyncNotifierProvider.autoDispose<
      HistoryRetentionNotifier,
      HistoryRetention
    >(HistoryRetentionNotifier.new, retry: noProviderRetry);

import 'dart:convert';

import 'package:dio/dio.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/core/models/admin_models.dart';

/// A cópia, a prévia e a restauração rodam dentro da requisição: num destino
/// remoto passam fácil do limite padrão de 15 s, e desistir antes mostraria
/// como falha algo que o servidor ainda está concluindo.
const Duration _copyTimeout = Duration(minutes: 10);

/// Listar as cópias consulta o destino, que pode estar numa rede lenta.
const Duration _listTimeout = Duration(minutes: 2);

/// Prévia de uma cópia: o que ela traz e o que pede atenção antes de aplicar
/// (outra `ENCRYPTION_KEY`, versão mais nova, o que ficou de fora).
typedef BackupPreview = ({BackupCountsResponse counts, List<String> warnings});

@immutable
class BackupUploadProgress {
  const BackupUploadProgress({
    required this.phase,
    required this.sentBytes,
    required this.totalBytes,
  });

  final String phase; // 'preview' | 'restore'
  final int sentBytes;
  final int totalBytes;

  double? get fraction =>
      totalBytes > 0 ? (sentBytes / totalBytes).clamp(0.0, 1.0) : null;

  /// Tudo enviado: daqui em diante quem trabalha é o servidor.
  bool get sent => totalBytes > 0 && sentBytes >= totalBytes;
}

@immutable
class BackupState {
  const BackupState({
    this.plan,
    this.run,
    this.storages = const <StorageOptionRef>[],
    this.loading = false,
    this.running = false,
    this.exporting = false,
    this.restoring = false,
    this.pendingBytes,
    this.pendingName,
    this.pendingCounts,
    this.upload,
    this.fullDownloadReceivedBytes,
    this.pendingWarnings = const <String>[],
    this.pendingOrigin,
    this.restoreNotes = const <String>[],
    this.lastRestore,
    this.error,
    this.storagesError,
    this.exportError,
    this.fileError,
  });

  final SystemBackupPlan? plan;

  /// A cópia em andamento segundo o SSE; nulo quando não há notícia dela.
  final SystemBackupRun? run;
  final List<StorageOptionRef> storages;
  final bool loading;
  final bool running;
  final bool exporting;
  final bool restoring;
  final Uint8List? pendingBytes;
  final String? pendingName;
  final BackupCountsResponse? pendingCounts;
  final List<String> pendingWarnings;

  /// Quando e por qual versão o arquivo escolhido foi feito, como ele diz.
  final String? pendingOrigin;

  /// O que ficou para o operador saber depois de restaurar: onde está a cópia
  /// da configuração anterior e os avisos do servidor.
  final List<String> restoreNotes;
  final BackupUploadProgress? upload;
  final int? fullDownloadReceivedBytes;
  final BackupRestoreResponse? lastRestore;

  /// Falha ao carregar o plano.
  final String? error;

  /// Falha ao listar os destinos. Não é o mesmo que não haver destinos.
  final String? storagesError;

  /// Falha da exportação (configurações ou banco completo).
  final String? exportError;

  /// Falha da restauração por arquivo.
  final String? fileError;

  /// Em andamento por esta tela ou pelo agendamento do servidor.
  bool get backupRunning =>
      running || (run?.running ?? false) || (plan?.running ?? false);

  bool get isDownloadingFull => fullDownloadReceivedBytes != null;

  BackupState copyWith({
    SystemBackupPlan? plan,
    SystemBackupRun? run,
    bool clearRun = false,
    List<StorageOptionRef>? storages,
    bool? loading,
    bool? running,
    bool? exporting,
    bool? restoring,
    Uint8List? pendingBytes,
    String? pendingName,
    BackupCountsResponse? pendingCounts,
    List<String>? pendingWarnings,
    String? pendingOrigin,
    List<String>? restoreNotes,
    bool clearPending = false,
    BackupUploadProgress? upload,
    bool clearUpload = false,
    int? fullDownloadReceivedBytes,
    bool clearFullDownload = false,
    BackupRestoreResponse? lastRestore,
    String? error,
    bool clearError = false,
    String? storagesError,
    bool clearStoragesError = false,
    String? exportError,
    bool clearExportError = false,
    String? fileError,
    bool clearFileError = false,
  }) {
    return BackupState(
      plan: plan ?? this.plan,
      run: clearRun ? null : (run ?? this.run),
      storages: storages ?? this.storages,
      loading: loading ?? this.loading,
      running: running ?? this.running,
      exporting: exporting ?? this.exporting,
      restoring: restoring ?? this.restoring,
      pendingBytes: clearPending ? null : (pendingBytes ?? this.pendingBytes),
      pendingName: clearPending ? null : (pendingName ?? this.pendingName),
      pendingCounts: clearPending
          ? null
          : (pendingCounts ?? this.pendingCounts),
      pendingWarnings: clearPending
          ? const <String>[]
          : (pendingWarnings ?? this.pendingWarnings),
      pendingOrigin: clearPending
          ? null
          : (pendingOrigin ?? this.pendingOrigin),
      restoreNotes: restoreNotes ?? this.restoreNotes,
      upload: clearUpload ? null : (upload ?? this.upload),
      fullDownloadReceivedBytes: clearFullDownload
          ? null
          : (fullDownloadReceivedBytes ?? this.fullDownloadReceivedBytes),
      lastRestore: lastRestore ?? this.lastRestore,
      error: clearError ? null : (error ?? this.error),
      storagesError: clearStoragesError
          ? null
          : (storagesError ?? this.storagesError),
      exportError: clearExportError ? null : (exportError ?? this.exportError),
      fileError: clearFileError ? null : (fileError ?? this.fileError),
    );
  }
}

class BackupNotifier extends Notifier<BackupState> {
  CancelToken? _fullDownloadCancel;
  // sessão: só cresce.
  int _planTicket = 0;

  @override
  BackupState build() {
    _fullDownloadCancel = null;
    ref.onDispose(() => _fullDownloadCancel?.cancel());
    // O aviso do fim de um backup pode ter saído enquanto a conexão estava
    // fora: ao reconectar, uma leitura só põe o plano em dia.
    ref.onDispose(
      ref.read(sseServiceProvider.notifier).onEvent(
        <String>['stream:connected'],
        (_, _) {
          // O que estiver em andamento chega de novo logo depois deste aviso.
          state = state.copyWith(clearRun: true);
          refreshPlanIfLoaded();
        },
      ),
    );
    return const BackupState();
  }

  Future<void> fetchPlan() async {
    // Só a última resposta vale: a do SSE e a do fim de um backup se cruzam.
    final ticket = ++_planTicket;
    state = state.copyWith(loading: true, clearError: true);
    final api = ref.read(apiClientProvider);
    try {
      final raw = await api.get<Map<String, dynamic>>('/backup/system');
      if (ticket != _planTicket) return;
      state = state.copyWith(plan: SystemBackupPlan.fromJson(raw));
    } catch (err) {
      if (ticket != _planTicket) return;
      state = state.copyWith(loading: false, error: describeError(err));
      return;
    }
    // Falha aqui não pode virar "nenhum destino": o formulário apagaria o
    // destino do plano ao salvar.
    try {
      final raw = await api.get<dynamic>('/storages');
      if (ticket != _planTicket) return;
      state = state.copyWith(
        storages: asJsonList<StorageOptionRef>(raw, StorageOptionRef.fromJson),
        loading: false,
        clearStoragesError: true,
      );
    } catch (err) {
      if (ticket != _planTicket) return;
      state = state.copyWith(loading: false, storagesError: describeError(err));
    }
  }

  void refreshPlanIfLoaded() {
    if (state.plan != null) {
      fetchPlan();
    }
  }

  Future<SystemBackupPlan> savePlan({
    required int? storageDestinationId,
    required bool backupEnabled,
    required int backupIntervalHours,
    required int backupRetention,
  }) async {
    final raw = await ref
        .read(apiClientProvider)
        .put<Map<String, dynamic>>(
          '/backup/system',
          data: <String, dynamic>{
            'storageDestinationId': storageDestinationId,
            'backupEnabled': backupEnabled,
            'backupIntervalHours': backupIntervalHours,
            'backupRetention': backupRetention,
          },
        );
    final saved = SystemBackupPlan.fromJson(raw);
    // Uma leitura feita antes de salvar não pode trazer o plano antigo de volta.
    _planTicket++;
    state = state.copyWith(plan: saved, loading: false, clearError: true);
    return saved;
  }

  Future<Map<String, dynamic>> runNow() async {
    state = state.copyWith(running: true);
    try {
      return await ref
          .read(apiClientProvider)
          .post<Map<String, dynamic>>(
            '/backup/system/run',
            timeout: _copyTimeout,
          );
    } finally {
      state = state.copyWith(running: false);
      fetchPlan();
    }
  }

  void applyRun(Map<String, dynamic> payload) {
    final run = SystemBackupRun.tryFromJson(payload);
    if (run != null) state = state.copyWith(run: run);
  }

  /// Pede o cancelamento da cópia em andamento; o "cancelando" e o fim chegam
  /// pelo SSE.
  Future<void> cancelRun(String id) async {
    await ref
        .read(apiClientProvider)
        .post<Map<String, dynamic>>('/backup/system/run/$id/cancel');
  }

  Future<List<SystemBackupCopy>> listCopies({int? storageId}) async {
    final raw = await ref
        .read(apiClientProvider)
        .get<dynamic>(
          '/backup/system/copies',
          queryParameters: storageId != null
              ? <String, dynamic>{'storageDestinationId': storageId}
              : null,
          timeout: _listTimeout,
        );
    return asJsonList<SystemBackupCopy>(raw, SystemBackupCopy.fromJson);
  }

  Future<BackupPreview> previewCopy(
    int storageDestinationId,
    String key,
  ) async {
    final raw = await ref
        .read(apiClientProvider)
        .post<Map<String, dynamic>>(
          '/backup/system/copies/preview',
          data: <String, dynamic>{
            'storageDestinationId': storageDestinationId,
            'key': key,
          },
          timeout: _copyTimeout,
        );
    return (
      counts: BackupCountsResponse.fromJson(raw),
      warnings: asStringList(raw['warnings']),
    );
  }

  Future<BackupCountsResponse> restoreCopy(
    int storageDestinationId,
    String key,
  ) async {
    final raw = await ref
        .read(apiClientProvider)
        .post<Map<String, dynamic>>(
          '/backup/system/copies/restore',
          data: <String, dynamic>{
            'storageDestinationId': storageDestinationId,
            'key': key,
          },
          timeout: _copyTimeout,
        );
    state = state.copyWith(restoreNotes: _restoreNotes(raw));
    return BackupCountsResponse.fromJson(raw);
  }

  static List<String> _restoreNotes(Map<String, dynamic> counts) {
    final safetyCopy = counts['safetyCopy'] as String?;
    return <String>[
      if (safetyCopy != null)
        'As configurações de antes foram guardadas no destino do plano: '
            '$safetyCopy. Para voltar atrás, use "Restaurar cópia".',
      ...asStringList(counts['warnings']),
    ];
  }

  void dismissRestoreNotes() {
    state = state.copyWith(restoreNotes: const <String>[]);
  }

  /// Exporta JSON de configuração (`GET /api/backup/export`).
  Future<({Uint8List bytes, String filename})?> exportConfig() async {
    state = state.copyWith(exporting: true, clearExportError: true);
    try {
      final raw = await ref
          .read(apiClientProvider)
          .get<Map<String, dynamic>>('/backup/export', timeout: _copyTimeout);
      final encoded = const JsonEncoder.withIndent('  ').convert(raw);
      return (
        bytes: Uint8List.fromList(utf8.encode(encoded)),
        filename: 'netmonitor-backup-${formatFileTimestamp()}.json',
      );
    } catch (err) {
      state = state.copyWith(exportError: describeError(err));
      return null;
    } finally {
      state = state.copyWith(exporting: false);
    }
  }

  /// Baixa backup completo (`.json.gz`) com progresso e cancelamento (`GET /api/backup/full`).
  Future<DownloadResult?> downloadFull() async {
    if (state.isDownloadingFull) return null;
    _fullDownloadCancel = CancelToken();
    state = state.copyWith(
      fullDownloadReceivedBytes: 0,
      clearExportError: true,
    );
    try {
      final result = await ref
          .read(apiClientProvider)
          .downloadBytes(
            '/backup/full',
            cancelToken: _fullDownloadCancel,
            onReceiveProgress: (received, _) {
              state = state.copyWith(fullDownloadReceivedBytes: received);
            },
          );
      return result;
    } on DioException catch (e) {
      if (e.type != DioExceptionType.cancel) {
        state = state.copyWith(
          exportError: 'Erro ao baixar o backup completo.',
        );
      }
      return null;
    } catch (err) {
      state = state.copyWith(exportError: describeError(err));
      return null;
    } finally {
      _fullDownloadCancel = null;
      state = state.copyWith(clearFullDownload: true);
    }
  }

  void cancelFullDownload() {
    _fullDownloadCancel?.cancel('Cancelado pelo operador');
  }

  /// Envia bytes crus para `POST /api/backup/preview` (NÃO multipart!).
  Future<bool> previewUploadedFile(Uint8List bytes, String filename) async {
    state = state.copyWith(
      clearPending: true,
      clearFileError: true,
      upload: BackupUploadProgress(
        phase: 'preview',
        sentBytes: 0,
        totalBytes: bytes.length,
      ),
    );
    try {
      final raw = await ref
          .read(apiClientProvider)
          .postRawBytes<Map<String, dynamic>>(
            '/backup/preview',
            bytes,
            onSendProgress: (sent, total) {
              state = state.copyWith(
                upload: BackupUploadProgress(
                  phase: 'preview',
                  sentBytes: sent,
                  totalBytes: total > 0 ? total : bytes.length,
                ),
              );
            },
          );
      state = state.copyWith(
        pendingBytes: bytes,
        pendingName: filename,
        pendingCounts: BackupCountsResponse.fromJson(raw),
        pendingWarnings: asStringList(raw['warnings']),
        pendingOrigin: _origin(raw),
        clearUpload: true,
      );
      return true;
    } catch (err) {
      state = state.copyWith(clearUpload: true, fileError: describeError(err));
      return false;
    }
  }

  static String? _origin(Map<String, dynamic> preview) {
    final generatedAt = preview['generatedAt'] as String?;
    if (parseDateOrNull(generatedAt) == null) return null;
    final version = preview['appVersion'] as String?;
    return 'Feito em ${formatDateTime(generatedAt)}'
        '${version == null || version.isEmpty ? '' : ' · versão $version'}';
  }

  /// O navegador ou o sistema não entregou o arquivo escolhido.
  void reportFileError(Object err) {
    state = state.copyWith(
      fileError: 'Não foi possível abrir o arquivo. ${describeError(err)}',
    );
  }

  void clearPendingFile() {
    state = state.copyWith(clearPending: true, clearFileError: true);
  }

  /// Envia bytes crus para `POST /api/backup/restore` (NÃO multipart!).
  Future<BackupRestoreResponse?> restorePendingFile() async {
    final bytes = state.pendingBytes;
    if (bytes == null) return null;
    state = state.copyWith(
      restoring: true,
      clearFileError: true,
      upload: BackupUploadProgress(
        phase: 'restore',
        sentBytes: 0,
        totalBytes: bytes.length,
      ),
    );
    try {
      final raw = await ref
          .read(apiClientProvider)
          .postRawBytes<Map<String, dynamic>>(
            '/backup/restore',
            bytes,
            onSendProgress: (sent, total) {
              state = state.copyWith(
                upload: BackupUploadProgress(
                  phase: 'restore',
                  sentBytes: sent,
                  totalBytes: total > 0 ? total : bytes.length,
                ),
              );
            },
          );
      final parsed = BackupRestoreResponse.fromJson(raw);
      state = state.copyWith(
        restoring: false,
        clearPending: true,
        clearUpload: true,
        lastRestore: parsed,
        restoreNotes: _restoreNotes(
          raw['counts'] is Map ? asJsonMap(raw['counts']) : raw,
        ),
      );
      return parsed;
    } catch (err) {
      state = state.copyWith(
        restoring: false,
        clearUpload: true,
        fileError: describeActionError(err),
      );
      return null;
    }
  }
}

final backupProvider = NotifierProvider<BackupNotifier, BackupState>(
  BackupNotifier.new,
);

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/models/pagination.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/utils/debouncer.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/latest_request.dart';
import 'package:netmonitor_app/features/core/models/admin_models.dart';

@immutable
class AuditState {
  const AuditState({
    this.filters = const AuditFilters(),
    this.entries = const <AuditLogEntry>[],
    this.meta,
    this.loading = false,
    this.error,
  });

  final AuditFilters filters;
  final List<AuditLogEntry> entries;
  final PaginationMeta? meta;
  final bool loading;
  final String? error;

  AuditState copyWith({
    AuditFilters? filters,
    List<AuditLogEntry>? entries,
    PaginationMeta? meta,
    bool clearMeta = false,
    bool? loading,
    String? error,
    bool clearError = false,
  }) {
    return AuditState(
      filters: filters ?? this.filters,
      entries: entries ?? this.entries,
      meta: clearMeta ? null : (meta ?? this.meta),
      loading: loading ?? this.loading,
      error: clearError ? null : (error ?? this.error),
    );
  }
}

class AuditNotifier extends Notifier<AuditState> {
  final LatestRequest _pageRequest = LatestRequest();
  final Debouncer _searchDebounce = Debouncer();

  /// Os filtros a que os registros da tela pertencem.
  AuditFilters? _loadedFilters;

  @override
  AuditState build() {
    _loadedFilters = null;
    ref.onDispose(_searchDebounce.cancel);
    return const AuditState();
  }

  Future<void> fetchPage({int page = 1, int limit = 20}) async {
    final ticket = _pageRequest.begin();
    final f = state.filters;
    state = state.copyWith(loading: true, clearError: true);
    try {
      final params = <String, dynamic>{
        'page': page,
        'limit': limit,
        if (f.userId != null) 'userId': f.userId,
        if (f.resourceType != null && f.resourceType!.isNotEmpty)
          'resourceType': f.resourceType,
        if (f.action != null && f.action!.isNotEmpty) 'action': f.action,
        if (f.periodDays != null)
          'from': DateTime.now()
              .toUtc()
              .subtract(Duration(days: f.periodDays!))
              .toIso8601String(),
        if (f.search.trim().isNotEmpty) 'q': f.search.trim(),
      };
      final raw = await ref
          .read(apiClientProvider)
          .get<dynamic>('/audit-logs', queryParameters: params);
      final paginated = PaginatedResult<AuditLogEntry>.fromDynamic(
        raw,
        AuditLogEntry.fromJson,
        fallbackPerPage: limit,
      );
      if (!_pageRequest.isCurrent(ticket)) return;
      _loadedFilters = f;
      state = state.copyWith(
        entries: paginated.data,
        meta: paginated.meta,
        loading: false,
      );
    } catch (err) {
      if (!_pageRequest.isCurrent(ticket)) return;
      state = state.copyWith(
        // Registros de outro filtro não ficam na tela como se fossem deste.
        entries: identical(_loadedFilters, f) ? null : const <AuditLogEntry>[],
        loading: false,
        error: describeError(err),
      );
    }
  }

  /// A busca espera a digitação parar: uma consulta por palavra, não por tecla.
  void searchChanged(String text) => _searchDebounce.run(
    () => applyFilters(state.filters.copyWith(search: text)),
  );

  Future<void> applyFilters(AuditFilters next) async {
    _searchDebounce.cancel();
    state = state.copyWith(filters: next, clearMeta: true);
    await fetchPage(page: 1);
  }

  Future<void> clearFilters() => applyFilters(const AuditFilters());
}

final auditProvider = NotifierProvider<AuditNotifier, AuditState>(
  AuditNotifier.new,
);

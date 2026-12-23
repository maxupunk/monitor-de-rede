import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/core/models/operations_models.dart';

@immutable
class MaintenanceWindowsState {
  const MaintenanceWindowsState({
    this.windows = const <MaintenanceWindow>[],
    this.loading = false,
    this.loaded = false,
    this.listError,
    this.error,
  });

  final List<MaintenanceWindow> windows;
  final bool loading;

  /// Já houve uma busca bem-sucedida: há o que atualizar.
  final bool loaded;

  /// Falha ao ler a lista; [error] é o da última ação.
  final String? listError;
  final String? error;

  MaintenanceWindowsState copyWith({
    List<MaintenanceWindow>? windows,
    bool? loading,
    bool? loaded,
    String? listError,
    bool clearListError = false,
    String? error,
    bool clearError = false,
  }) {
    return MaintenanceWindowsState(
      windows: windows ?? this.windows,
      loading: loading ?? this.loading,
      loaded: loaded ?? this.loaded,
      listError: clearListError ? null : (listError ?? this.listError),
      error: clearError ? null : (error ?? this.error),
    );
  }
}

class MaintenanceWindowsNotifier extends Notifier<MaintenanceWindowsState> {
  @override
  MaintenanceWindowsState build() => const MaintenanceWindowsState();

  Future<void> fetchWindows() async {
    state = state.copyWith(loading: true);
    try {
      final raw = await ref
          .read(apiClientProvider)
          .get<dynamic>('/maintenance-windows');
      state = state.copyWith(
        windows: asJsonList<MaintenanceWindow>(raw, MaintenanceWindow.fromJson),
        loading: false,
        loaded: true,
        clearListError: true,
      );
    } catch (err) {
      state = state.copyWith(loading: false, listError: describeError(err));
    }
  }

  /// Para a reconexão do SSE: só busca se alguma tela já abriu a lista.
  Future<void> refreshIfLoaded() async {
    if (state.loaded) await fetchWindows();
  }

  Future<bool> createWindow(Map<String, dynamic> payload) async {
    state = state.copyWith(clearError: true);
    try {
      final raw = await ref
          .read(apiClientProvider)
          .post<Map<String, dynamic>>('/maintenance-windows', data: payload);
      // A recarga pelo SSE pode ter chegado antes desta resposta.
      final created = MaintenanceWindow.fromJson(raw);
      state = state.copyWith(
        windows: <MaintenanceWindow>[
          ...state.windows.where((w) => w.id != created.id),
          created,
        ],
      );
      return true;
    } catch (err) {
      state = state.copyWith(error: describeError(err));
      return false;
    }
  }

  Future<bool> updateWindow(int id, Map<String, dynamic> payload) async {
    state = state.copyWith(clearError: true);
    try {
      final raw = await ref
          .read(apiClientProvider)
          .put<Map<String, dynamic>>('/maintenance-windows/$id', data: payload);
      final updated = MaintenanceWindow.fromJson(raw);
      state = state.copyWith(
        windows: state.windows
            .map((w) => w.id == id ? updated : w)
            .toList(growable: false),
      );
      return true;
    } catch (err) {
      state = state.copyWith(error: describeError(err));
      return false;
    }
  }

  Future<bool> deleteWindow(int id) async {
    state = state.copyWith(clearError: true);
    try {
      await ref
          .read(apiClientProvider)
          .delete<dynamic>('/maintenance-windows/$id');
      state = state.copyWith(
        windows: state.windows.where((w) => w.id != id).toList(growable: false),
      );
      return true;
    } catch (err) {
      state = state.copyWith(error: describeError(err));
      return false;
    }
  }
}

final maintenanceWindowsProvider =
    NotifierProvider<MaintenanceWindowsNotifier, MaintenanceWindowsState>(
      MaintenanceWindowsNotifier.new,
    );

/// Guarda de "só a última resposta vale": cada pedido novo invalida os que
/// ainda estão no ar, para uma resposta atrasada não sobrescrever a nova.
class LatestRequest {
  int _version = 0;

  /// Começa um pedido e devolve a senha dele.
  int begin() => ++_version;

  /// Descarta a resposta de qualquer pedido que ainda não voltou.
  void invalidate() => _version++;

  bool isCurrent(int ticket) => ticket == _version;
}

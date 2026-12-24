import 'dart:convert';

/// O conteúdo do token de sessão; vazio se ele não for legível. Só para
/// comparar tokens entre si: quem valida é a central.
Map<String, dynamic> _claimsOf(String? token) {
  final parts = token?.split('.');
  if (parts == null || parts.length != 3) return const <String, dynamic>{};
  try {
    final claims = jsonDecode(
      utf8.decode(base64Url.decode(base64Url.normalize(parts[1]))),
    );
    return claims is Map<String, dynamic> ? claims : const <String, dynamic>{};
  } catch (_) {
    return const <String, dynamic>{};
  }
}

String? _text(Object? value) =>
    value is String && value.isNotEmpty ? value : null;

/// A sessão a que o token pertence (`sid`): a mesma nas renovações e na troca
/// da própria senha.
String? sessionIdOf(String? token) => _text(_claimsOf(token)['sid']);

/// Os dois tokens são da mesma conta? É o que separa um token renovado de outra
/// pessoa que entrou.
bool isSameAccount(String? a, String? b) {
  if (a == null || b == null) return false;
  if (a == b) return true;
  final account = _text(_claimsOf(a)['pid']);
  return account != null && account == _text(_claimsOf(b)['pid']);
}

/// [token] foi emitido antes de [other]? Sem o instante da emissão, é de uma
/// versão anterior da central: mais antigo que qualquer um que o tenha.
bool isOlderToken(String token, String other) {
  int issuedAt(String value) {
    final at = _claimsOf(value)['iat'];
    return at is num ? at.toInt() : 0;
  }

  return issuedAt(token) < issuedAt(other);
}

/// O prazo do próprio token já passou? Sem prazo legível, não se sabe.
bool isExpiredToken(String token, DateTime now) {
  final at = _claimsOf(token)['exp'];
  return at is num && at.toInt() * 1000 <= now.millisecondsSinceEpoch;
}

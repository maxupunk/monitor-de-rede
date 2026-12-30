import 'package:url_launcher/url_launcher.dart';

/// Abre [url] fora do app (navegador do sistema). URL inválida é ignorada.
Future<void> openExternalUrl(String url) async {
  final uri = Uri.tryParse(url.trim());
  if (uri == null || !uri.hasScheme) return;
  await launchUrl(uri, mode: LaunchMode.externalApplication);
}

/// Leva a pessoa a [url] na própria aba (no app, ao navegador): o fim de um
/// fluxo que começou em outro site e precisa voltar a ele.
Future<bool> continueAtUrl(String url) async {
  final uri = Uri.tryParse(url.trim());
  if (uri == null || !uri.hasScheme) return false;
  return launchUrl(
    uri,
    mode: LaunchMode.externalApplication,
    webOnlyWindowName: '_self',
  );
}

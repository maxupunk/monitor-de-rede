import 'package:url_launcher/url_launcher.dart';

/// Abre [url] fora do app (navegador do sistema). URL inválida é ignorada.
Future<void> openExternalUrl(String url) async {
  final uri = Uri.tryParse(url.trim());
  if (uri == null || !uri.hasScheme) return;
  await launchUrl(uri, mode: LaunchMode.externalApplication);
}

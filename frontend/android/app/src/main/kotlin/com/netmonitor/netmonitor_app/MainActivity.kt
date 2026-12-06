package com.netmonitor.netmonitor_app

import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import androidx.core.content.FileProvider
import androidx.core.content.pm.PackageInfoCompat
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodCall
import io.flutter.plugin.common.MethodChannel
import java.io.File
import java.security.MessageDigest
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import java.util.concurrent.RejectedExecutionException

class MainActivity : FlutterActivity() {
    private val mainHandler = Handler(Looper.getMainLooper())
    private val ioExecutor: ExecutorService = Executors.newSingleThreadExecutor()
    private var updaterChannel: MethodChannel? = null

    @Volatile
    private var isEngineAttached: Boolean = false

    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        super.configureFlutterEngine(flutterEngine)
        isEngineAttached = true
        updaterChannel = MethodChannel(
            flutterEngine.dartExecutor.binaryMessenger,
            UPDATER_CHANNEL,
        ).also { channel ->
            channel.setMethodCallHandler(::handleUpdaterCall)
        }
    }

    override fun cleanUpFlutterEngine(flutterEngine: FlutterEngine) {
        isEngineAttached = false
        updaterChannel?.setMethodCallHandler(null)
        updaterChannel = null
        super.cleanUpFlutterEngine(flutterEngine)
    }

    override fun onDestroy() {
        isEngineAttached = false
        ioExecutor.shutdown()
        super.onDestroy()
    }

    private fun handleUpdaterCall(call: MethodCall, result: MethodChannel.Result) {
        when (call.method) {
            "getInstalledVersion" -> handleGetInstalledVersion(result)
            "getUpdatesDir" -> handleGetUpdatesDir(result)
            "verifySha256" -> handleVerifySha256(call, result)
            "canRequestPackageInstalls" -> handleCanRequestPackageInstalls(result)
            "openUnknownSourcesSettings" -> handleOpenUnknownSourcesSettings(result)
            "installApk" -> handleInstallApk(call, result)
            else -> result.notImplemented()
        }
    }

    private fun handleGetInstalledVersion(result: MethodChannel.Result) {
        try {
            val packageInfo = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                packageManager.getPackageInfo(
                    packageName,
                    PackageManager.PackageInfoFlags.of(0),
                )
            } else {
                @Suppress("DEPRECATION")
                packageManager.getPackageInfo(packageName, 0)
            }
            val versionName = packageInfo.versionName ?: ""
            val versionCode = PackageInfoCompat.getLongVersionCode(packageInfo)
            result.success(
                mapOf(
                    "versionName" to versionName,
                    "versionCode" to versionCode,
                ),
            )
        } catch (e: Exception) {
            result.error("PACKAGE_INFO_ERROR", e.message ?: "Falha ao ler versão instalada.", null)
        }
    }

    private fun handleGetUpdatesDir(result: MethodChannel.Result) {
        try {
            val dir = File(cacheDir, UPDATES_DIR_NAME)
            if (!dir.exists() && !dir.mkdirs()) {
                result.error("STORAGE_ERROR", "Não foi possível criar o diretório de atualizações.", null)
                return
            }
            if (!dir.isDirectory) {
                result.error("STORAGE_ERROR", "Caminho de atualizações não é um diretório.", null)
                return
            }
            result.success(dir.canonicalPath)
        } catch (e: Exception) {
            result.error("STORAGE_ERROR", e.message ?: "Falha ao preparar diretório de atualizações.", null)
        }
    }

    private fun handleVerifySha256(call: MethodCall, result: MethodChannel.Result) {
        val filePath = call.argument<String>("filePath")?.trim().orEmpty()
        val expectedSha256 = call.argument<String>("expectedSha256")?.trim().orEmpty()
        if (filePath.isEmpty() || expectedSha256.isEmpty()) {
            result.error("INVALID_ARGUMENT", "Parâmetros filePath e expectedSha256 são obrigatórios.", null)
            return
        }
        if (ioExecutor.isShutdown || !isEngineAttached) {
            result.error("UNAVAILABLE", "Atividade em encerramento.", null)
            return
        }

        try {
            ioExecutor.execute {
                try {
                    val targetFile = resolveSafeUpdateFile(filePath)
                    if (targetFile == null) {
                        postError(result, "INVALID_PATH", "Arquivo fora do diretório de atualizações.")
                        return@execute
                    }
                    if (!targetFile.isFile) {
                        postError(result, "FILE_NOT_FOUND", "Arquivo APK não encontrado para verificação.")
                        return@execute
                    }

                    val actualSha256 = computeSha256Hex(targetFile)
                    val matches = actualSha256.equals(expectedSha256, ignoreCase = true)
                    postSuccess(result, matches)
                } catch (e: Exception) {
                    postError(result, "VERIFY_ERROR", e.message ?: "Falha ao verificar SHA-256.")
                }
            }
        } catch (_: RejectedExecutionException) {
            result.error("UNAVAILABLE", "Atividade em encerramento.", null)
        }
    }

    private fun handleCanRequestPackageInstalls(result: MethodChannel.Result) {
        val allowed = Build.VERSION.SDK_INT < Build.VERSION_CODES.O ||
            packageManager.canRequestPackageInstalls()
        result.success(allowed)
    }

    private fun handleOpenUnknownSourcesSettings(result: MethodChannel.Result) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) {
            result.success(true)
            return
        }

        val candidates = listOf(
            Intent(
                Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                Uri.parse("package:$packageName"),
            ),
            Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES),
            Intent(
                Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                Uri.parse("package:$packageName"),
            ),
        )

        var lastNotFound: ActivityNotFoundException? = null
        for (intent in candidates) {
            intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            try {
                startActivity(intent)
                result.success(true)
                return
            } catch (e: ActivityNotFoundException) {
                lastNotFound = e
            } catch (e: Exception) {
                result.error(
                    "SETTINGS_ERROR",
                    e.message ?: "Falha ao abrir configurações de instalação.",
                    null,
                )
                return
            }
        }

        result.error(
            "SETTINGS_UNAVAILABLE",
            lastNotFound?.message ?: "Tela de permissão de fontes desconhecidas indisponível.",
            null,
        )
    }

    private fun handleInstallApk(call: MethodCall, result: MethodChannel.Result) {
        val filePath = call.argument<String>("filePath")?.trim().orEmpty()
        if (filePath.isEmpty()) {
            result.error("INVALID_ARGUMENT", "Parâmetro filePath é obrigatório.", null)
            return
        }

        try {
            val targetFile = resolveSafeUpdateFile(filePath)
            if (targetFile == null) {
                result.error("INVALID_PATH", "Arquivo fora do diretório de atualizações.", null)
                return
            }
            if (!targetFile.isFile) {
                result.error("FILE_NOT_FOUND", "Arquivo APK não encontrado.", null)
                return
            }
            if (targetFile.length() <= 0L) {
                result.error("INVALID_FILE", "Arquivo APK vazio ou corrompido.", null)
                return
            }
            if (!targetFile.name.endsWith(".apk", ignoreCase = true)) {
                result.error("INVALID_FILE", "O arquivo informado não possui extensão .apk.", null)
                return
            }

            val apkUri = FileProvider.getUriForFile(
                this,
                "$packageName$FILE_PROVIDER_AUTHORITY_SUFFIX",
                targetFile,
            )
            val intent = Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(apkUri, APK_MIME_TYPE)
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
            startActivity(intent)
            result.success(true)
        } catch (e: ActivityNotFoundException) {
            result.error("INSTALLER_UNAVAILABLE", e.message ?: "Instalador de pacotes indisponível.", null)
        } catch (e: Exception) {
            result.error("INSTALL_ERROR", e.message ?: "Falha ao iniciar instalação do APK.", null)
        }
    }

    private fun resolveSafeUpdateFile(filePath: String): File? {
        val updatesRoot = File(cacheDir, UPDATES_DIR_NAME).canonicalFile
        val targetFile = File(filePath).canonicalFile
        val rootPath = updatesRoot.path
        val expectedPrefix = if (rootPath.endsWith(File.separator)) {
            rootPath
        } else {
            "$rootPath${File.separator}"
        }
        return if (targetFile.path.startsWith(expectedPrefix)) targetFile else null
    }

    private fun computeSha256Hex(file: File): String {
        val digest = MessageDigest.getInstance("SHA-256")
        file.inputStream().use { input ->
            val buffer = ByteArray(HASH_BUFFER_BYTES)
            while (true) {
                val bytesRead = input.read(buffer)
                if (bytesRead == -1) break
                if (bytesRead > 0) {
                    digest.update(buffer, 0, bytesRead)
                }
            }
        }
        return bytesToHex(digest.digest())
    }

    private fun bytesToHex(bytes: ByteArray): String {
        val chars = CharArray(bytes.size * 2)
        for (index in bytes.indices) {
            val value = bytes[index].toInt() and 0xFF
            chars[index * 2] = HEX_DIGITS[value ushr 4]
            chars[index * 2 + 1] = HEX_DIGITS[value and 0x0F]
        }
        return String(chars)
    }

    private fun postSuccess(result: MethodChannel.Result, value: Any?) {
        mainHandler.post {
            if (!isEngineAttached || isDestroyed || isFinishing) return@post
            result.success(value)
        }
    }

    private fun postError(result: MethodChannel.Result, code: String, message: String) {
        mainHandler.post {
            if (!isEngineAttached || isDestroyed || isFinishing) return@post
            result.error(code, message, null)
        }
    }

    companion object {
        private const val UPDATER_CHANNEL = "com.netmonitor.app/updater"
        private const val UPDATES_DIR_NAME = "apk_updates"
        private const val FILE_PROVIDER_AUTHORITY_SUFFIX = ".apk_update_provider"
        private const val APK_MIME_TYPE = "application/vnd.android.package-archive"
        private const val HASH_BUFFER_BYTES = 64 * 1024
        private val HEX_DIGITS = "0123456789abcdef".toCharArray()
    }
}

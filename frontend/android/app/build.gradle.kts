import java.io.File
import java.util.Properties
import org.gradle.api.GradleException

plugins {
    id("com.android.application")
    // The Flutter Gradle Plugin must be applied after the Android and Kotlin Gradle plugins.
    id("dev.flutter.flutter-gradle-plugin")
}

val keystoreProperties = Properties()
val keystorePropertiesFile = rootProject.file("key.properties")
if (keystorePropertiesFile.isFile) {
    keystorePropertiesFile.inputStream().use { keystoreProperties.load(it) }
}

fun signingValue(propertyKey: String, envKey: String): String? =
    keystoreProperties.getProperty(propertyKey)?.trim()?.takeIf { it.isNotEmpty() }
        ?: System.getenv(envKey)?.trim()?.takeIf { it.isNotEmpty() }

val releaseStorePath = signingValue("storeFile", "ANDROID_KEYSTORE_PATH")
val releaseStorePassword = signingValue("storePassword", "ANDROID_KEYSTORE_PASSWORD")
val releaseKeyAlias = signingValue("keyAlias", "ANDROID_KEY_ALIAS")
val releaseKeyPassword = signingValue("keyPassword", "ANDROID_KEY_PASSWORD")

val releaseStoreFile = releaseStorePath?.let { rawPath ->
    val direct = File(rawPath)
    when {
        direct.isAbsolute -> direct
        rootProject.file(rawPath).isFile -> rootProject.file(rawPath)
        else -> file(rawPath)
    }
}

val hasReleaseSigning =
    releaseStoreFile != null &&
        releaseStoreFile.isFile &&
        releaseStorePassword != null &&
        releaseKeyAlias != null &&
        releaseKeyPassword != null

val hasPartialSigning =
    !hasReleaseSigning &&
        listOf(releaseStorePath, releaseStorePassword, releaseKeyAlias, releaseKeyPassword)
            .any { it != null }

val requireReleaseSigning =
    System.getenv("ANDROID_REQUIRE_RELEASE_SIGNING").equals("true", ignoreCase = true)
val isCi = System.getenv("CI").equals("true", ignoreCase = true)

if (requireReleaseSigning && !hasReleaseSigning) {
    throw GradleException(
        "ANDROID_REQUIRE_RELEASE_SIGNING=true, mas a assinatura de release Android não está " +
            "completa ou o arquivo keystore não existe.",
    )
}

if (hasPartialSigning) {
    if (isCi) {
        throw GradleException(
            "Configuração parcial de assinatura Android release detectada no CI; " +
                "abortando para evitar fallback silencioso para chave debug.",
        )
    }
    logger.warn(
        "Configuração de assinatura Android release incompleta ou keystore ausente; " +
            "usando assinatura debug como fallback.",
    )
}

android {
    namespace = "com.netmonitor.netmonitor_app"
    compileSdk = flutter.compileSdkVersion
    ndkVersion = flutter.ndkVersion

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    defaultConfig {
        // TODO: Specify your own unique Application ID (https://developer.android.com/studio/build/application-id.html).
        applicationId = "com.netmonitor.app"
        // You can update the following values to match your application needs.
        // For more information, see: https://flutter.dev/to/review-gradle-config.
        minSdk = flutter.minSdkVersion
        targetSdk = flutter.targetSdkVersion
        // Uses the version code from pubspec.yaml. When using split APKs, 1000 * ABI_VERSION
        // is added automatically by Flutter. (https://developer.android.com/studio/build/configure-apk-splits#configure-APK-versions)
        // You can force using the value of versionCode by specifying the `-P force-version-code-ignoring-abi=true`
        // flag during build.
        versionCode = flutter.versionCode
        versionName = flutter.versionName
    }

    signingConfigs {
        if (hasReleaseSigning) {
            create("release") {
                storeFile = releaseStoreFile
                storePassword = releaseStorePassword
                keyAlias = releaseKeyAlias
                keyPassword = releaseKeyPassword
            }
        }
    }

    buildTypes {
        release {
            signingConfig = if (hasReleaseSigning) {
                signingConfigs.getByName("release")
            } else {
                signingConfigs.getByName("debug")
            }
        }
    }
}

kotlin {
    compilerOptions {
        jvmTarget = org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17
    }
}

flutter {
    source = "../.."
}

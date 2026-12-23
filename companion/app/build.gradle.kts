import java.io.File
import java.util.Properties

plugins {
    id("com.android.application")
}

val signingProps = Properties().apply {
    val f = File(System.getProperty("user.home"), ".eink-release-signing.properties")
    if (f.isFile) f.inputStream().use { load(it) }
}
fun signingVal(envKey: String, propKey: String): String =
    System.getenv(envKey)?.takeIf { it.isNotBlank() } ?: signingProps.getProperty(propKey, "").trim()

val releaseStoreFile = signingVal("EINK_KEYSTORE_FILE", "storeFile")
val hasReleaseSigning = releaseStoreFile.isNotEmpty() && File(releaseStoreFile).isFile

val appVersionCode = (findProperty("versionCode") as String?)?.toIntOrNull() ?: 1
val appVersionName = (findProperty("versionName") as String?)?.takeIf { it.isNotBlank() } ?: "0.1-dev"

android {
    namespace = "io.github.jrm224.einkcompanion"
    compileSdk = 36
    defaultConfig {
        applicationId = "io.github.jrm224.einkcompanion"
        minSdk = 33
        targetSdk = 36
        versionCode = appVersionCode
        versionName = appVersionName
    }
    signingConfigs {
        if (hasReleaseSigning) {
            create("release") {
                storeFile = File(releaseStoreFile)
                storePassword = signingVal("EINK_KEYSTORE_PASS", "storePassword")
                keyAlias = signingVal("EINK_KEY_ALIAS", "keyAlias")
                keyPassword = signingVal("EINK_KEY_PASS", "keyPassword")
            }
        }
    }
    buildTypes {
        release {
            isMinifyEnabled = false
            signingConfig = if (hasReleaseSigning) signingConfigs.getByName("release") else signingConfigs.getByName("debug")
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    lint {
        checkReleaseBuilds = false
    }
}

dependencies {
    implementation("androidx.core:core-ktx:1.17.0")
    // On-device Gemma (LiteRT-LM): offline replacement for the Gemini API.
    implementation("com.google.ai.edge.litertlm:litertlm-android:0.19.0")
    // QR encoding + camera/image QR decoding for the offline E-Ink QR wallet.
    implementation("com.google.zxing:core:3.5.3")
}

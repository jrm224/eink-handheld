plugins {
    id("com.android.application")
}

android {
    namespace = "com.jeremimiller.einkcompanion"
    compileSdk = 36
    defaultConfig {
        applicationId = "com.jeremimiller.einkcompanion"
        minSdk = 33
        targetSdk = 36
        versionCode = 1
        versionName = "0.1"
    }
    buildTypes {
        release {
            isMinifyEnabled = false
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

dependencies {
    implementation("androidx.core:core-ktx:1.17.0")
    // On-device Gemma (LiteRT-LM): offline replacement for the Gemini API.
    implementation("com.google.ai.edge.litertlm:litertlm-android:0.19.0")
}

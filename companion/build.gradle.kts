buildscript {
    dependencies {
        // AGP's built-in Kotlin uses this version: LiteRT-LM is built with Kotlin 2.4.
        classpath("org.jetbrains.kotlin:kotlin-gradle-plugin:2.4.0")
    }
}

plugins {
    id("com.android.application") version "9.4.1" apply false
}

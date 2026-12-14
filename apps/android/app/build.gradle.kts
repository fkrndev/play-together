plugins {
    id("com.android.application")
}

android {
    namespace = "dev.playtogether"
    compileSdk = 35

    defaultConfig {
        applicationId = "dev.playtogether"
        minSdk = 26
        targetSdk = 35
        versionCode = 1
        versionName = "0.1"
        ndk { abiFilters += listOf("x86_64", "arm64-v8a", "armeabi-v7a") }
    }

    sourceSets {
        getByName("main") {
            jniLibs.srcDir("../../../target/android-jni")
        }
    }
}

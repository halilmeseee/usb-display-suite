plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "com.halil.usbdisplay"
    compileSdk = 34

    defaultConfig {
        applicationId = "com.halil.usbdisplay"
        minSdk = 30
        targetSdk = 34
        versionCode = 1
        versionName = "1.0.0"

        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
    }

    // Optional release signing. The keystore never lives in the repo: point UD_KEYSTORE (env var or
    // Gradle property) at it and pass the passwords the same way. Without it the release APK stays
    // unsigned and scripts/package-release.ps1 ships the (debug-key signed) Debug build instead.
    fun signingValue(name: String): String? =
        (project.findProperty(name) as String?) ?: System.getenv(name)
    val releaseKeystore = signingValue("UD_KEYSTORE")?.let { file(it) }?.takeIf { it.isFile }
    if (releaseKeystore != null) {
        signingConfigs {
            create("release") {
                storeFile = releaseKeystore
                storePassword = signingValue("UD_KEYSTORE_PASSWORD")
                keyAlias = signingValue("UD_KEY_ALIAS")
                keyPassword = signingValue("UD_KEY_PASSWORD") ?: signingValue("UD_KEYSTORE_PASSWORD")
            }
        }
    }

    buildTypes {
        release {
            if (releaseKeystore != null) signingConfig = signingConfigs.getByName("release")
            isMinifyEnabled = false
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro"
            )
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
    }

    testOptions {
        unitTests.isReturnDefaultValues = true
    }
}

dependencies {
    implementation("androidx.core:core-ktx:1.12.0")
    implementation("androidx.appcompat:appcompat:1.6.1")

    testImplementation("junit:junit:4.13.2")
    testImplementation("org.json:json:20231013")
}

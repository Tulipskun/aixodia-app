plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("com.google.devtools.ksp")
    id("org.jetbrains.kotlin.plugin.compose")
    id("app.cash.paparazzi")
}

// The password and alias of the signing key are not in this repository: this
// repo is public, and the key it signs releases with must not have its password
// published next to it. They arrive in the environment instead, from the CI
// secret or the shell of whoever is building, under the same names DroidIME
// uses so the two apps are configured the same way. A build that has the
// keystore but not the password stops here rather than producing an APK signed
// by a different key, which would force every phone to uninstall first.
fun signingSecret(name: String): String =
    System.getenv(name)?.takeIf { it.isNotBlank() }
        ?: throw GradleException(
            "$name is not set. The AIxodia signing key's password is not stored in " +
                "this repository; export $name before building."
        )

android {
    namespace = "com.tulipskun.aixodia"
    compileSdk = 35

    defaultConfig {
        applicationId = "com.tulipskun.aixodia"
        minSdk = 26
        targetSdk = 35
        // A release overrides both with -PaixodiaVersionCode / -PaixodiaVersionName
        // (see scripts/release.sh) so every Release installs OVER the previous one:
        // same applicationId + same stable signature + higher versionCode = no
        // uninstall, Room cache kept. The defaults are only what a plain debug
        // build — one that is never published — carries.
        versionCode = (findProperty("aixodiaVersionCode") as String?)?.toIntOrNull() ?: 1
        versionName = (findProperty("aixodiaVersionName") as String?) ?: "0.1.0"
        // Public GitHub OAuth App client id used by Authorization Code + PKCE.
        // The client secret stays on the Engine and is never shipped in this APK.
        // Override with -PGithubClientId=… for a different OAuth App.
        buildConfigField(
            "String",
            "GITHUB_CLIENT_ID",
            "\"${findProperty("GithubClientId") ?: "Ov23lieKSrKCRs5YKwdO"}\"",
        )
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
        vectorDrawables { useSupportLibrary = true }
        ndk { abiFilters += listOf("arm64-v8a") }
    }

    signingConfigs {
        // Stable key for sideload: every build signs with the SAME key, so
        // updates install over the old APK with data preserved. The keystore is
        // not in this repository either: CI stages it from the private
        // Tulipskun/aixodia-keys repo over a read-only deploy key, and a local
        // build gets it from that repo's fetch.sh. A local build without a
        // keystore falls back to the default debug key. The key that used to sit
        // in this repository was replaced on 2026-09-25: a public repository
        // must not publish the key that signs its own updates.
        create("stable") {
            val stableKeystore = file("aixodia-debug.keystore")
            if (stableKeystore.exists()) {
                storeFile = stableKeystore
                storeType = "PKCS12"
                storePassword = signingSecret("ANDROID_KEYSTORE_PASSWORD")
                keyAlias = signingSecret("ANDROID_KEY_ALIAS")
                keyPassword = signingSecret("ANDROID_KEY_PASSWORD")
            }
        }
    }

    buildTypes {
        getByName("debug") {
            val stableKeystore = file("aixodia-debug.keystore")
            if (stableKeystore.exists()) {
                signingConfig = signingConfigs.getByName("stable")
            }
        }
        release {
            val stableKeystore = file("aixodia-debug.keystore")
            if (stableKeystore.exists()) {
                signingConfig = signingConfigs.getByName("stable")
            }
            isMinifyEnabled = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions { jvmTarget = "17" }
    buildFeatures { compose = true; buildConfig = true }
    packaging { resources { excludes += "/META-INF/{AL2.0,LGPL2.1}" } }
}

dependencies {
    val composeBom = platform("androidx.compose:compose-bom:2024.10.01")
    implementation(composeBom); androidTestImplementation(composeBom)

    implementation("androidx.core:core-ktx:1.15.0")
    implementation("androidx.browser:browser:1.8.0")
    implementation("androidx.activity:activity-compose:1.9.3")
    implementation("androidx.lifecycle:lifecycle-viewmodel-compose:2.8.7")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.8.7")
    implementation("androidx.navigation:navigation-compose:2.8.4")
    implementation("androidx.datastore:datastore-preferences:1.1.1")
    implementation("androidx.security:security-crypto:1.1.0")

    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.ui:ui-tooling-preview")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.material:material-icons-extended")

    implementation("androidx.room:room-runtime:2.6.1")
    implementation("androidx.room:room-ktx:2.6.1")
    ksp("androidx.room:room-compiler:2.6.1")

    testImplementation("junit:junit:4.13.2")
    testImplementation("org.jetbrains.kotlinx:kotlinx-coroutines-test:1.9.0")
    testImplementation("org.mockito.kotlin:mockito-kotlin:5.4.0")
    // Android stubs org.json in local unit tests; the real one is needed to
    // exercise the run-event mapper without a device.
    testImplementation("org.json:json:20240303")
    // A real HTTP answer on a loopback port: the rendezvous read and the engine
    // exchange are both field-name contracts, and a mock object would not catch
    // a renamed field.
    testImplementation("com.squareup.okhttp3:mockwebserver:4.12.0")

    implementation("com.squareup.okhttp3:okhttp:4.12.0")
    implementation("com.squareup.retrofit2:retrofit:2.11.0")
    implementation("com.squareup.retrofit2:converter-moshi:2.11.0")
    implementation("com.squareup.moshi:moshi-kotlin:1.15.2")
    ksp("com.squareup.moshi:moshi-kotlin-codegen:1.15.2")

    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.9.0")

    debugImplementation("androidx.compose.ui:ui-tooling")
    debugImplementation("androidx.compose.ui:ui-test-manifest")
}

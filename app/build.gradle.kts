import java.util.Properties

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("com.google.devtools.ksp")
    id("org.jetbrains.kotlin.plugin.compose")
    id("app.cash.paparazzi")
}

// The signing material is not in this repository: this repo is public, and the
// key that signs its own updates must not be published with it. The keystore
// and the signing.properties that describes it arrive together from the private
// Tulipskun/aixodia-keys repo -- CI stages them over a read-only deploy key, and
// a local build copies them with that repo's fetch.sh.
//
// No key material means a debug key, as before. A keystore without its
// properties would mean signing with a key nobody described, so that stops
// instead: an APK signed by the wrong key forces every phone to uninstall
// first, and that is not something to discover after a release.
val signing: Properties? =
    file("signing.properties").takeIf { it.exists() }?.let { f ->
        Properties().apply { f.inputStream().use { load(it) } }
    }

if (file("aixodia-debug.keystore").exists() && signing == null) {
    throw GradleException(
        "aixodia-debug.keystore is present but signing.properties is not. Both come " +
            "from the private Tulipskun/aixodia-keys repo; copy them together."
    )
}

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
            if (signing != null) {
                storeFile = file(signing.getProperty("storeFile"))
                storeType = signing.getProperty("storeType")
                storePassword = signing.getProperty("storePassword")
                keyAlias = signing.getProperty("keyAlias")
                keyPassword = signing.getProperty("keyPassword")
            }
        }
    }

    buildTypes {
        getByName("debug") {
            if (signing != null) {
                signingConfig = signingConfigs.getByName("stable")
            }
        }
        release {
            if (signing != null) {
                signingConfig = signingConfigs.getByName("stable")
            }
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions { jvmTarget = "17" }
    buildFeatures { compose = true; buildConfig = true }
    androidResources { noCompress += listOf("gz", "tgz") }
    packaging { resources { excludes += "/META-INF/{AL2.0,LGPL2.1}" } }
    lint { checkReleaseBuilds = false }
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

// ---------------------------------------------------------------------------
// The Rust runtime (runtime/) is built from source into jniLibs before the app
// is packaged.
//
// It used to be a prebuilt .so copied in by hand, which meant the binary in git
// could drift from the source that produced it and a review could not see what
// changed. Now the Android build runs `scripts/build-runtime.sh`, so the .so in
// jniLibs is always produced from the checked-in Rust. A machine without the
// Rust/NDK toolchain can pass -PaixodiaSkipRuntime to reuse whatever .so is
// already in jniLibs (useful for Kotlin-only work), and the task reports that
// choice loudly.
val rustRuntimeSkip = providers.gradleProperty("aixodiaSkipRuntime").isPresent

val buildRustRuntime by tasks.registering(Exec::class) {
    group = "build"
    description = "Compiles runtime/ into app/src/main/jniLibs/arm64-v8a/libaixodia_runtime.so"
    workingDir = rootProject.projectDir
    commandLine("bash", "scripts/build-runtime.sh")
    onlyIf { !rustRuntimeSkip }
    doFirst {
        logger.lifecycle("building the Rust runtime from runtime/ …")
    }
}

tasks.matching { it.name.startsWith("merge") && it.name.endsWith("JniLibFolders") }.configureEach {
    dependsOn(buildRustRuntime)
}

if (rustRuntimeSkip) {
    logger.lifecycle("aixodiaSkipRuntime set: reusing the existing libaixodia_runtime.so")
}

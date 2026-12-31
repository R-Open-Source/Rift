plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

val version = rootProject.file("../../Cargo.toml").readLines()
    .first { it.startsWith("version = ") }.substringAfter('"').substringBefore('"')
val (major, minor, patch) = version.split(".").map(String::toInt)

val edition = file("../../generated/android/assets/rift-edition").readText().trim()
check(edition in listOf("online", "offline")) { "Run tools/mobile.sh android offline|online" }

android {
    namespace = "org.ropensource.rift"
    compileSdk = 35
    defaultConfig {
        applicationId = "org.ropensource.rift"
        minSdk = 28
        targetSdk = 35
        versionCode = major * 1_000_000 + minor * 1_000 + patch
        versionName = version
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
        // Do not ship a JNA ABI unless the corresponding Rust library exists.
        ndk {
            val libraries = file("../../generated/android/jniLibs")
            val selected = listOf("arm64-v8a", "x86_64").filter { libraries.resolve("$it/librift_mobile.so").isFile }
            check(selected.isNotEmpty()) { "Run tools/mobile.sh android before building" }
            abiFilters.addAll(selected)
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions { jvmTarget = "17" }
    buildFeatures { compose = true }
    if (edition == "online") {
        sourceSets.getByName("test").java.srcDir("src/onlineTest/java")
        for (kind in listOf("debug", "release")) {
            sourceSets.getByName(kind).manifest.srcFile("src/online/AndroidManifest.xml")
        }
    }
    sourceSets.getByName("main") {
        java.srcDir("../../generated/android")
        java.srcDir("src/$edition/java")
        assets.srcDir("../../generated/android/assets")
        jniLibs.srcDir("../../generated/android/jniLibs")
        res.srcDir("../../generated/android/res")
    }
}

dependencies {
    implementation(platform("androidx.compose:compose-bom:2025.05.01"))
    implementation("androidx.activity:activity-compose:1.10.1")
    implementation("androidx.lifecycle:lifecycle-viewmodel-ktx:2.8.7")
    implementation("androidx.compose.foundation:foundation")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.material:material-icons-core:1.7.8")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.9.0")
    implementation("net.java.dev.jna:jna:5.17.0@aar")
    if (edition == "online") {
        implementation("com.google.zxing:core:3.5.4")
        implementation("com.journeyapps:zxing-android-embedded:4.3.0@aar")
    }
    testImplementation("junit:junit:4.13.2")
    androidTestImplementation("androidx.test:runner:1.6.2")
    androidTestImplementation("androidx.test.ext:junit:1.2.1")
}

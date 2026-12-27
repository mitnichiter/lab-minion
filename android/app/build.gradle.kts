plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
    id("org.jetbrains.kotlin.plugin.serialization")
}

val stableKeystore = providers.environmentVariable("LABMINION_ANDROID_KEYSTORE_PATH")
    .map { rootProject.file(it) }
    .getOrElse(rootProject.file("../.local/android-signing/admin-release.p12"))
fun signingSecret(name: String): String =
    providers.environmentVariable(name).orNull?.takeIf { it.isNotBlank() }
        ?: error("Missing stable Android signing credential: $name. Use scripts/Set-AndroidSigning.ps1 -ExportEnvironment or the authorized GitHub workflow.")

android {
    namespace = "dev.labminion.admin"
    compileSdk = 35
    defaultConfig {
        applicationId = "dev.labminion.admin"
        minSdk = 26
        targetSdk = 35
        versionCode = 2
        versionName = "0.2.0"
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
    }
    signingConfigs {
        create("stablePrivate") {
            check(stableKeystore.isFile) { "Stable Android signing keystore is missing; ephemeral debug signing is not permitted." }
            storeFile = stableKeystore
            storeType = "PKCS12"
            storePassword = signingSecret("LABMINION_ANDROID_STORE_PASSWORD")
            keyAlias = signingSecret("LABMINION_ANDROID_KEY_ALIAS")
            keyPassword = signingSecret("LABMINION_ANDROID_KEY_PASSWORD")
        }
    }
    buildTypes {
        getByName("debug") { signingConfig = signingConfigs.getByName("stablePrivate") }
        getByName("release") { signingConfig = signingConfigs.getByName("stablePrivate") }
    }
    buildFeatures { compose = true }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions { jvmTarget = "17" }
    sourceSets["main"].assets.srcDir(layout.buildDirectory.dir("generated/adminAssets"))
    packaging { resources.excludes += "/META-INF/{AL2.0,LGPL2.1}" }
    testOptions { unitTests.isReturnDefaultValues = true }
}

val prepareAdminProvisioning by tasks.registering(Copy::class) {
    val provisioning = rootProject.file("../.local/admin-provision.json")
    from(provisioning)
    into(layout.buildDirectory.dir("generated/adminAssets"))
    rename { "admin.json" }
    doFirst {
        check(provisioning.isFile) { "Private one-time admin provisioning is missing. Configure .local/admin-provision.json before building the authorized APK." }
    }
}
tasks.named("preBuild").configure { dependsOn(prepareAdminProvisioning) }

dependencies {
    implementation(platform("androidx.compose:compose-bom:2025.04.01"))
    implementation("androidx.activity:activity-compose:1.10.1")
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.ui:ui-tooling-preview")
    implementation("androidx.compose.foundation:foundation")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.material:material-icons-extended")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.9.0")
    implementation("androidx.lifecycle:lifecycle-viewmodel-compose:2.9.0")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.10.2")
    implementation("org.jetbrains.kotlinx:kotlinx-serialization-json:1.8.1")
    implementation("com.squareup.okhttp3:okhttp:4.12.0")
    debugImplementation("androidx.compose.ui:ui-tooling")
    testImplementation("junit:junit:4.13.2")
    testImplementation("com.squareup.okhttp3:mockwebserver:4.12.0")
    testImplementation("org.jetbrains.kotlinx:kotlinx-coroutines-test:1.10.2")
    testImplementation("com.squareup.okhttp3:okhttp-tls:4.12.0")
    androidTestImplementation(platform("androidx.compose:compose-bom:2025.04.01"))
    androidTestImplementation("androidx.compose.ui:ui-test-junit4")
    androidTestImplementation("androidx.test:runner:1.6.2")
    androidTestImplementation("androidx.test:core-ktx:1.6.1")
    androidTestImplementation("androidx.test.ext:junit-ktx:1.2.1")
    debugImplementation("androidx.compose.ui:ui-test-manifest")
}

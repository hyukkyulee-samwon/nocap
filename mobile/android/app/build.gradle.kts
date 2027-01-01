import java.util.Properties
import javax.inject.Inject
import org.gradle.process.ExecOperations

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
    id("org.jetbrains.kotlin.plugin.serialization")
}

val preferredNdk = "27.1.12297006"
val generatedLibraries = layout.buildDirectory.dir("generated/rustJniLibs")
val koAsrLibraries = layout.buildDirectory.dir("generated/koasrJniLibs")
val koAsrAssets = layout.buildDirectory.dir("generated/koasrAssets")

val localProperties = Properties().apply {
    val file = rootProject.file("local.properties")
    if (file.isFile) file.inputStream().use { load(it) }
}
val sdkLocation = localProperties.getProperty("sdk.dir") ?: providers.environmentVariable("ANDROID_HOME").orNull
    ?: providers.environmentVariable("ANDROID_SDK_ROOT").orNull
    ?: File(System.getProperty("user.home"), "Library/Android/sdk").path
val ndkRoot = rootProject.file(sdkLocation).resolve("ndk")
val selectedNdk = ndkRoot.resolve(preferredNdk).takeIf { it.isDirectory }
    ?: ndkRoot.listFiles()?.filter { it.isDirectory && it.resolve("source.properties").isFile }
        ?.maxByOrNull { com.android.repository.Revision.parseRevision(it.name) }
    ?: ndkRoot.resolve(preferredNdk)

android {
    namespace = "com.nocap.mobile"
    compileSdk = 36
    buildToolsVersion = "36.0.0"
    ndkVersion = selectedNdk.name

    defaultConfig {
        applicationId = "com.nocap.mobile"
        minSdk = 26
        targetSdk = 35
        versionCode = 10
        versionName = "1.9.35-beta.1"
        ndk { abiFilters += "arm64-v8a" }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    buildFeatures { compose = true; buildConfig = true }
    buildTypes {
        release {
            isMinifyEnabled = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
        }
    }
    sourceSets["main"].jniLibs.srcDir(files(generatedLibraries).builtBy("buildRustCore"))
    sourceSets["main"].jniLibs.srcDir(files(koAsrLibraries).builtBy("buildKoAsr"))
    sourceSets["main"].assets.srcDir(files(koAsrAssets).builtBy("buildKoAsr"))
    packaging { jniLibs { useLegacyPackaging = false } }
}

kotlin {
    compilerOptions { jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17) }
}

dependencies {
    implementation(platform("androidx.compose:compose-bom:2025.04.01"))
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.material:material-icons-extended")
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.ui:ui-tooling-preview")
    implementation("androidx.activity:activity-compose:1.10.1")
    implementation("com.journeyapps:zxing-android-embedded:4.3.0")
    implementation("androidx.appcompat:appcompat:1.7.0")
    implementation("androidx.lifecycle:lifecycle-viewmodel-compose:2.8.7")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.8.7")
    implementation("org.jetbrains.kotlinx:kotlinx-serialization-json:1.8.0")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.10.1")
    testImplementation("junit:junit:4.13.2")
}

abstract class BuildRustCore : DefaultTask() {
    @get:Inject abstract val processes: ExecOperations
    @get:Internal abstract val repository: DirectoryProperty
    @get:Internal abstract val ndkDirectory: DirectoryProperty
    @get:OutputDirectory abstract val destination: DirectoryProperty

    @TaskAction
    fun build() {
        val repo = repository.get().asFile
        val ndk = ndkDirectory.get().asFile
        check(ndk.isDirectory) { "Install the Android NDK at $ndk" }
        val os = System.getProperty("os.name").lowercase()
        val platform = when {
            os.contains("mac") -> "darwin"
            os.contains("linux") -> "linux"
            else -> error("The Rust Android build requires macOS or Linux")
        }
        val llvm = ndk.resolve("toolchains/llvm/prebuilt").listFiles()
            ?.firstOrNull { it.name.startsWith("$platform-") && it.isDirectory }?.resolve("bin")
            ?: error("Missing NDK toolchain for $platform")
        val target = "aarch64-linux-android"
        val clang = llvm.resolve("${target}26-clang").absolutePath
        processes.exec {
            workingDir(repo)
            environment("CARGO_TARGET_DIR", repo.resolve("target").absolutePath)
            environment("CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER", clang)
            environment("CC_aarch64_linux_android", clang)
            environment("AR_aarch64_linux_android", llvm.resolve("llvm-ar").absolutePath)
            environment("RUSTFLAGS", "-C link-arg=-Wl,-z,max-page-size=16384 -C link-arg=-Wl,-z,common-page-size=16384")
            commandLine("cargo", "build", "--release", "--locked", "--target", target, "-p", "nocap-mobile-core")
        }
        val library = repo.resolve("target/$target/release/libnocap_mobile_core.so")
        val output = destination.get().asFile
        output.mkdirs()
        library.copyTo(output.resolve(library.name), overwrite = true)
    }
}

val buildRustCore = tasks.register<BuildRustCore>("buildRustCore") {
    repository.set(rootProject.projectDir.parentFile.parentFile)
    ndkDirectory.set(selectedNdk)
    destination.set(generatedLibraries.map { it.dir("arm64-v8a") })
    // Cargo owns dependency tracking, including workspace and toolchain changes.
    outputs.upToDateWhen { false }
}
tasks.named("preBuild") { dependsOn(buildRustCore) }

val buildKoAsr = tasks.register<Exec>("buildKoAsr") {
    val script = rootProject.file("koasr/build-native.sh")
    val shared = rootProject.file("../../macos/koasr/native")
    inputs.file(rootProject.file("../../docs/licenses/KoASR-Model-Licenses.txt"))
    inputs.files(script, script.resolveSibling("KoAsrJni.cpp"), shared.resolve("KoASR.cpp"), shared.resolve("KoASR.h"))
    inputs.property("ndkVersion", selectedNdk.name)
    outputs.dirs(koAsrLibraries, koAsrAssets)
    commandLine("bash", script.absolutePath, selectedNdk.absolutePath, sdkLocation,
        koAsrLibraries.get().dir("arm64-v8a").asFile.absolutePath, koAsrAssets.get().asFile.absolutePath)
}
tasks.named("preBuild") { dependsOn(buildKoAsr) }

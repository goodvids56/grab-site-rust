import com.android.build.api.dsl.ApplicationExtension
import javax.inject.Inject

plugins {
	id("com.android.application")
}

/** The version of grab-site, from ../Cargo.toml. */
val cargoVersion: String = providers.fileContents(rootProject.layout.projectDirectory.file("../Cargo.toml")).asText
	.map { Regex("""^version = "(.+)"$""", RegexOption.MULTILINE).find(it)!!.groupValues[1] }
	.get()

val abiNames = providers.gradleProperty("grabSite.abis").orElse("arm64-v8a,x86_64").map { it.split(",") }

configure<ApplicationExtension> {
	namespace = "com.grabsite.rust"
	compileSdk = 36
	ndkVersion = "28.2.13676358"

	defaultConfig {
		applicationId = "com.grabsite.rust"
		minSdk = 26
		targetSdk = 36
		versionName = cargoVersion
		// 4.1.0 is 4001000.
		versionCode = cargoVersion.substringBefore('-').split(".").fold(0) { code, part -> code * 1000 + part.toInt() }
	}

	val keystore = System.getenv("ANDROID_KEYSTORE")
	signingConfigs {
		if (keystore != null) {
			create("release") {
				storeFile = file(keystore)
				storePassword = System.getenv("ANDROID_KEYSTORE_PASSWORD")
				keyAlias = System.getenv("ANDROID_KEY_ALIAS")
				keyPassword = System.getenv("ANDROID_KEY_PASSWORD")
			}
		}
	}

	buildTypes {
		release {
			signingConfig = signingConfigs.getByName(if (keystore != null) "release" else "debug")
		}
	}

	// Android only runs programs that are files installed by the package manager.
	packaging {
		jniLibs.useLegacyPackaging = true
	}

	lint {
		warningsAsErrors = true
		// Newer versions of things come out all the time.
		disable += listOf("AndroidGradlePluginVersion", "GradleDependency", "NewerVersionAvailable", "OldTargetApi")
		// It asks for rules for Android 11 and earlier too, where allowBackup="false" is enough.
		disable += "DataExtractionRules"
	}
}

/** Builds the Rust programs with build-native.sh; cargo decides what is out of date. */
abstract class CargoBuild @Inject constructor(private val exec: ExecOperations) : DefaultTask() {
	@get:Internal
	abstract val script: RegularFileProperty

	@get:Internal
	abstract val ndk: DirectoryProperty

	@get:Input
	abstract val abis: ListProperty<String>

	@get:OutputDirectory
	abstract val outputDir: DirectoryProperty

	init {
		outputs.upToDateWhen { false }
	}

	@TaskAction
	fun build() {
		val out = outputDir.get().asFile
		out.deleteRecursively()
		exec.exec {
			environment("ANDROID_NDK_HOME", ndk.get().asFile.path)
			commandLine(listOf(script.get().asFile.path, out.path) + abis.get())
		}
	}
}

val cargoBuild = tasks.register<CargoBuild>("cargoBuild") {
	script = rootProject.layout.projectDirectory.file("build-native.sh")
	ndk = androidComponents.sdkComponents.ndkDirectory
	abis = abiNames
}

androidComponents.onVariants { variant ->
	variant.sources.jniLibs?.addGeneratedSourceDirectory(cargoBuild, CargoBuild::outputDir)
}

dependencies {
	testImplementation("junit:junit:4.13.2")
}

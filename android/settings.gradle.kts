pluginManagement {
	repositories {
		google()
		// Google's copy of Maven Central, which often refuses the shared
		// addresses of CI runners with "429 Too Many Requests".
		maven("https://maven-central.storage-download.googleapis.com/maven2/")
		mavenCentral()
		gradlePluginPortal()
	}
}

dependencyResolutionManagement {
	repositoriesMode = RepositoriesMode.FAIL_ON_PROJECT_REPOS
	repositories {
		google()
		maven("https://maven-central.storage-download.googleapis.com/maven2/")
		mavenCentral()
	}
}

rootProject.name = "grab-site"
include(":app")

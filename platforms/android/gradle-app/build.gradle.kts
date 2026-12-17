plugins {
    id("com.android.application") version "8.9.1" apply false
    id("org.jetbrains.kotlin.android") version "2.1.20" apply false
    id("org.jetbrains.kotlin.plugin.compose") version "2.1.20" apply false
    id("org.jetbrains.kotlin.plugin.serialization") version "2.1.20" apply false
}

tasks.register("testDebugUnitTest") {
    dependsOn(":app:testGithubDebugUnitTest", ":app:testPlayDebugUnitTest")
}

tasks.register("lintDebug") {
    dependsOn(":app:lintGithubDebug", ":app:lintPlayDebug")
}

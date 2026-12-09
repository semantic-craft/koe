package com.semanticcraft.koe.core

internal class PendingSnapshotDecode(
    val json: String,
    val sessionEpoch: Long,
    val projectedNowSec: Long,
)

internal sealed class DecodedSnapshotOutcome {
    internal class Valid(val snapshot: HostSnapshot) : DecodedSnapshotOutcome()
    internal class Failed(
        val message: String,
        val diagnostic: KoeLogger.PendingError,
    ) : DecodedSnapshotOutcome()
}

internal fun decodeSnapshotJson(
    json: String,
    isFixture: Boolean,
    decoder: (String) -> HostSnapshot,
    expectedAbiVersion: Int = HostSessionStore.EXPECTED_ABI_VERSION,
): DecodedSnapshotOutcome {
    val decoded = try {
        decoder(json)
    } catch (error: Exception) {
        val op = if (isFixture) "decode_fixture" else "decode_snapshot"
        val diag = KoeLogger.PendingError(
            "KoeSession",
            op,
            "snapshot decode failed",
            error.javaClass.simpleName,
            error,
        )
        return DecodedSnapshotOutcome.Failed("无法读取数据引擎的回应，请重新打开应用。", diag)
    }
    if (decoded.version != expectedAbiVersion) {
        val op = if (isFixture) "fixture_version" else "snapshot_version"
        val diag = KoeLogger.PendingError(
            "KoeSession",
            op,
            "expected=$expectedAbiVersion actual=${decoded.version}",
            "snapshot_version_mismatch",
        )
        return DecodedSnapshotOutcome.Failed("数据引擎返回了不兼容的版本。", diag)
    }
    return DecodedSnapshotOutcome.Valid(decoded)
}

internal fun preservesNativeErrorForCommand(commandType: String): Boolean =
    commandType == "sync_audio_inputs" ||
        commandType == "sync_app_metadata" ||
        commandType.startsWith("local_asr_")

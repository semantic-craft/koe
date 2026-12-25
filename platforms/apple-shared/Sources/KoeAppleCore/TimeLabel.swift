import Darwin
import Foundation

public enum TimeLabel {
    public static func duration(_ ms: UInt64) -> String {
        String(format: "%02d:%02d", ms / 60_000, (ms / 1000) % 60)
    }

    public static func date(_ seconds: UInt64) -> String {
        Date(timeIntervalSince1970: Double(seconds)).formatted(.dateTime.month().day().hour().minute())
    }

    public static func timeOfDay(_ seconds: UInt64) -> String {
        var raw = time_t(clamping: seconds)
        var local = tm()
        localtime_r(&raw, &local)
        return String(format: "%02d:%02d", local.tm_hour, local.tm_min)
    }
}

import CKoeHostApi
import Foundation

extension HostSessionStore {
    public func nextTimerDelayMs(nowEpochSec: UInt64 = 0) -> Int64 {
        guard handle != 0 else { return -1 }
        return koe_host_session_next_timer_delay_ms(handle, nowEpochSec)
    }
}

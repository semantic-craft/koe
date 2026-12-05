@testable import KoeMacUI
import Testing

struct DjiBatteryDisplayTests {
    @Test func mapsInvertedDumlBatteryLevelsToHumanLabels() {
        #expect(DjiBatteryDisplay.label(for: 1) == "满电")
        #expect(DjiBatteryDisplay.symbol(for: 1) == "battery.100percent")
        #expect(DjiBatteryDisplay.label(for: 2) == "电量充足")
        #expect(DjiBatteryDisplay.label(for: 4) == "电量中等")
        #expect(DjiBatteryDisplay.label(for: 6) == "电量偏低")
        #expect(DjiBatteryDisplay.label(for: 7) == "电量不足")
        #expect(DjiBatteryDisplay.symbol(for: 7) == "battery.0percent")
        #expect(DjiBatteryDisplay.label(for: 0) == nil)
        #expect(DjiBatteryDisplay.label(for: 8) == nil)
    }
}

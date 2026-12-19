/// Physical controls shared by the two Apple hosts. Connection and transfer status come from the device snapshot.
public enum RecordingGuide {
    public static let bean = "按下侧键，橙灯亮起后说话。轻敲两下正面标记重点。再按侧键，橙灯熄灭即停止。"
    public static let pairing = "如指示灯闪烁提示配对，按一下充电盒按钮确认。"
    public static let dji = "长按发射器电源键 2 秒开机。短按开始内录，再短按停止。放回支持导出的充电盒，用 USB-C 数据线连接。"
    public static let receiver = "实时录音时，把接收器接到 Mac，打开发射器。在「今天」确认音源为 DJI，再点「开始录音」。"
}

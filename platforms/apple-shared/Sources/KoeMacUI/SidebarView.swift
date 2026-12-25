import SwiftUI

public struct SidebarView: View {
    let store: HostSessionStore
    @State private var showUpdatePopover = false
    @State private var showBeanPopover = false
    @State private var showDjiPopover = false
    @State private var hoveredSection: HostSection?
    @State private var isBeanHovered = false
    @State private var isDjiHovered = false

    public init(store: HostSessionStore) { self.store = store }

    public var body: some View {
        let sidebar = store.sidebar
        VStack(alignment: .leading, spacing: AppSpacing.xs) {
            brandHeader(sidebar)

            ForEach(HostSection.menuSections, id: \.self) { dest in
                if dest == .settings {
                    KoeHairlineDivider()
                        .padding(.vertical, AppSpacing.sm)
                }
                navigationRow(dest, sidebar: sidebar)
            }

            Spacer(minLength: AppSpacing.md)
            if sidebar.showBeanDock || sidebar.showDjiDock {
                KoeHairlineDivider()
                    .padding(.bottom, AppSpacing.xs)
                VStack(spacing: AppSpacing.xs) {
                    if sidebar.showBeanDock {
                        beanDockButton(sidebar)
                    }
                    if sidebar.showDjiDock {
                        djiDockButton
                    }
                }
            }
        }
        .padding(AppSpacing.md)
        .frame(width: 208)
        .background(KoeSidebarVisualEffect())
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Sidebar.container)
        .onChange(of: store.updatePopoverRequestCount) { _, newValue in
            if newValue > 0 {
                showUpdatePopover = true
            }
        }
    }

    private func brandHeader(_ sidebar: SidebarSlice) -> some View {
        HStack(spacing: AppSpacing.sm) {
            KoeDayringMark(size: 28)
            Text("Koe")
                .font(.system(size: AppFontSizes.md, weight: .semibold))
                .foregroundStyle(AppColors.textPrimary)
                .lineLimit(1)
                .layoutPriority(1)
            Spacer(minLength: 4)
            Button {
                showUpdatePopover.toggle()
            } label: {
                HStack(spacing: 4) {
                    if sidebar.hasAvailableUpdate {
                        Circle()
                            .fill(AppColors.brandLive)
                            .frame(width: 6, height: 6)
                    }
                    Text("v\(sidebar.appVersion)")
                        .font(.system(size: AppFontSizes.xs, weight: .medium))
                        .foregroundStyle(sidebar.hasAvailableUpdate ? AppColors.brandAccent : AppColors.textMuted)
                        .monospacedDigit()
                        .lineLimit(1)
                        .truncationMode(.tail)
                }
                .padding(.horizontal, 8)
                .frame(height: 22)
                .background(AppColors.bgSubtle.opacity(0.75), in: Capsule())
                .overlay(
                    Capsule().stroke(
                        (sidebar.hasAvailableUpdate ? AppColors.brandAccent.opacity(0.45) : AppColors.border).opacity(0.85),
                        lineWidth: 0.5
                    )
                )
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .focusEffectDisabled()
            .help("版本 v\(sidebar.appVersion)（构建 \(sidebar.appBuild)），点击检查软件更新")
            .accessibilityIdentifier(KoeAccessibilityID.Sidebar.versionButton)
            .accessibilityValue(sidebar.hasAvailableUpdate ? "update_available" : "v\(sidebar.appVersion)")
            .popover(isPresented: $showUpdatePopover, arrowEdge: .bottom) {
                AppUpdateSettingsCard(store: store)
                    .frame(width: 360)
                    .padding(AppSpacing.md)
                    .background(AppColors.surfaceElevated)
                    .foregroundStyle(AppColors.textPrimary)
                    .tint(AppColors.brandAccent)
            }
        }
        .padding(.horizontal, AppSpacing.xs)
        .padding(.top, AppSpacing.sm)
        .padding(.bottom, AppSpacing.md)
    }

    private func beanDockStatus(_ sidebar: SidebarSlice) -> String {
        if sidebar.deviceConnected {
            return [sidebar.deviceState, sidebar.batteryPercent.map { "\($0)%" }]
                .compactMap { $0 }
                .joined(separator: " ")
        }
        if sidebar.beanControlState == "released" {
            return "已让出"
        }
        return sidebar.deviceState
    }

    private func beanDockButton(_ sidebar: SidebarSlice) -> some View {
        Button {
            showBeanPopover.toggle()
        } label: {
            HStack(spacing: 6) {
                Circle()
                    .fill(
                        sidebar.deviceConnected
                            ? AppColors.success
                            : (sidebar.devicePhase == "disconnected" ? AppColors.textMuted : AppColors.warning)
                    )
                    .frame(width: 7, height: 7)
                Text("录音豆")
                    .font(.system(size: AppFontSizes.xs, weight: .semibold))
                    .foregroundStyle(AppColors.textPrimary)
                    .lineLimit(1)
                Text(beanDockStatus(sidebar))
                    .font(.system(size: AppFontSizes.xs))
                    .foregroundStyle(AppColors.textSecondary)
                    .monospacedDigit()
                    .lineLimit(1)
                Spacer(minLength: 2)
                Image(systemName: "chevron.right")
                    .font(.system(size: 10, weight: .medium))
                    .foregroundStyle(AppColors.textMuted)
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 7)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(
                isBeanHovered ? AppColors.hoverFill.opacity(0.75) : AppColors.bgSubtle.opacity(0.55),
                in: RoundedRectangle(cornerRadius: AppRadii.cardInner, style: .continuous)
            )
            .overlay(
                RoundedRectangle(cornerRadius: AppRadii.cardInner, style: .continuous)
                    .stroke(AppColors.border.opacity(0.65), lineWidth: 0.5)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .focusEffectDisabled()
        .onHover { hovering in isBeanHovered = hovering }
        .accessibilityLabel("录音豆，\(beanDockStatus(sidebar))")
        .accessibilityIdentifier(KoeAccessibilityID.Sidebar.beanDockButton)
        .accessibilityValue(sidebar.deviceConnected ? "connected" : sidebar.devicePhase)
        .popover(isPresented: $showBeanPopover, arrowEdge: .trailing) {
            BeanDevicePopoverView(store: store)
        }
    }

    private var djiDockButton: some View {
        let dji = store.djiSlice
        return Button {
            showDjiPopover.toggle()
        } label: {
            VStack(alignment: .leading, spacing: AppSpacing.xs) {
                HStack(spacing: 6) {
                    Circle().fill(dji.statusColor(store.today.picker)).frame(width: 7, height: 7)
                    Text(dji.displayName)
                        .font(.system(size: AppFontSizes.xs, weight: .semibold))
                        .foregroundStyle(AppColors.textPrimary)
                        .lineLimit(1)
                    Spacer(minLength: 2)
                    Image(systemName: "chevron.right")
                        .font(.system(size: 10, weight: .medium))
                        .foregroundStyle(AppColors.textMuted)
                }
                Text(store.today.picker?.djiBadge ?? dji.displayStatus)
                    .foregroundStyle(AppColors.textSecondary)
                    .lineLimit(1)
            }
            .font(.system(size: AppFontSizes.xs))
            .padding(.horizontal, 10)
            .padding(.vertical, 7)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(
                isDjiHovered ? AppColors.hoverFill.opacity(0.75) : AppColors.bgSubtle.opacity(0.55),
                in: RoundedRectangle(cornerRadius: AppRadii.cardInner, style: .continuous)
            )
            .overlay(
                RoundedRectangle(cornerRadius: AppRadii.cardInner, style: .continuous)
                    .stroke(AppColors.border.opacity(0.65), lineWidth: 0.5)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .focusEffectDisabled()
        .onHover { hovering in isDjiHovered = hovering }
        .accessibilityLabel("\(dji.displayName)，\(store.today.picker?.djiBadge ?? dji.displayStatus)")
        .accessibilityIdentifier(KoeAccessibilityID.Sidebar.djiDockButton)
        .accessibilityValue(dji.audioReady ? "ready" : (dji.connected ? "connected" : "disconnected"))
        .help("DJI 硬件控制与充电仓导入")
        .popover(isPresented: $showDjiPopover, arrowEdge: .trailing) {
            DjiDevicePopoverView(store: store)
        }
    }

    private func navigationRow(_ dest: HostSection, sidebar: SidebarSlice) -> some View {
        let selected = dest == (HostSection(rawValue: sidebar.section)?.sidebarSection ?? .today)
        let hovered = hoveredSection == dest
        let count: Int? = switch dest {
        case .records: sidebar.recordCount
        case .tasks: sidebar.activeTaskCount
        default: nil
        }
        return Button {
            store.send(.navigate(section: dest.rawValue))
        } label: {
            HStack(spacing: 10) {
                Image(systemName: dest.icon)
                    .frame(width: 18)
                    .foregroundStyle(selected ? AppColors.textPrimary : AppColors.textSecondary)
                Text(dest.title)
                    .lineLimit(1)
                    .layoutPriority(1)
                Spacer(minLength: 4)
                if let count {
                    Text("\(count)")
                        .font(.system(size: AppFontSizes.xs, weight: selected ? .semibold : .regular))
                        .foregroundStyle(selected ? AppColors.textPrimary : AppColors.textMuted)
                        .monospacedDigit()
                }
            }
            .font(.system(size: AppFontSizes.sm, weight: selected ? .semibold : .regular))
            .foregroundStyle(selected ? AppColors.textPrimary : AppColors.textSecondary)
            .padding(.horizontal, AppSpacing.md)
            .frame(maxWidth: .infinity, minHeight: 33, alignment: .leading)
            .background(
                selected ? AppColors.accentSoft.opacity(0.9) : (hovered ? AppColors.hoverFill.opacity(0.55) : Color.clear),
                in: RoundedRectangle(cornerRadius: AppRadii.control, style: .continuous)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .focusEffectDisabled()
        .accessibilityIdentifier(KoeAccessibilityID.Sidebar.navItem(dest.rawValue))
        .accessibilityValue(selected ? "selected" : "unselected")
        .onHover { isHovering in
            if isHovering {
                hoveredSection = dest
            } else if hoveredSection == dest {
                hoveredSection = nil
            }
        }
    }
}

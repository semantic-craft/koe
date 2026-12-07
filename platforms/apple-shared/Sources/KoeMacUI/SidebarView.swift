import SwiftUI

public struct SidebarView: View {
    let store: HostSessionStore
    @State private var showUpdatePopover = false
    @State private var showBeanPopover = false

    public init(store: HostSessionStore) { self.store = store }

    public var body: some View {
        let sidebar = store.sidebar
        VStack(alignment: .leading, spacing: 4) {
            brandHeader(sidebar)

            ForEach(HostSection.menuSections, id: \.self) { dest in
                if dest == .settings { Divider().padding(.vertical, 6) }
                navigationRow(dest, sidebar: sidebar)
            }

            Spacer(minLength: 12)
            DjiSidebarStatusView(store: store)
            if sidebar.showBeanDock {
                beanDockButton(sidebar)
            }
        }
        .padding(12)
        .frame(width: 196)
        .background(AppColors.bgPanel)
        .onChange(of: store.updatePopoverRequestCount) { _, newValue in
            if newValue > 0 {
                showUpdatePopover = true
            }
        }
    }

    private func brandHeader(_ sidebar: SidebarSlice) -> some View {
        HStack(spacing: 8) {
            Image(systemName: "waveform")
                .foregroundStyle(AppColors.accent)
                .frame(width: 28, height: 28)
                .background(AppColors.accentSoft, in: RoundedRectangle(cornerRadius: 8))
            Text("Koe")
                .font(.system(size: AppFontSizes.md, weight: .semibold))
                .lineLimit(1)
                .layoutPriority(1)
            Spacer(minLength: 4)
            Button {
                showUpdatePopover.toggle()
            } label: {
                HStack(spacing: 4) {
                    if sidebar.hasAvailableUpdate {
                        Circle()
                            .fill(AppColors.warning)
                            .frame(width: 6, height: 6)
                    }
                    Text("v\(sidebar.appVersion)")
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(sidebar.hasAvailableUpdate ? AppColors.warning : AppColors.textMuted)
                        .monospacedDigit()
                        .lineLimit(1)
                        .truncationMode(.tail)
                }
                .padding(.horizontal, 6)
                .frame(height: 24)
                .background(AppColors.bgSubtle, in: Capsule())
                .overlay(Capsule().stroke(sidebar.hasAvailableUpdate ? AppColors.warning.opacity(0.4) : AppColors.border))
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .focusEffectDisabled()
            .help("版本 v\(sidebar.appVersion)（构建 \(sidebar.appBuild)），点击检查软件更新")
            .popover(isPresented: $showUpdatePopover, arrowEdge: .bottom) {
                AppUpdateSettingsCard(store: store)
                    .frame(width: 360)
                    .padding(10)
                    .background(AppColors.surface0)
                    .preferredColorScheme(.light)
            }
        }
        .padding(.horizontal, 8)
        .padding(.top, 12)
        .padding(.bottom, 14)
    }

    private func beanDockButton(_ sidebar: SidebarSlice) -> some View {
        Button {
            showBeanPopover.toggle()
        } label: {
            HStack(spacing: 5) {
                Circle().fill(sidebar.deviceConnected ? AppColors.success : AppColors.textMuted)
                    .frame(width: 5, height: 5)
                Text("录音豆  " + sidebar.deviceState)
                    .font(.system(size: AppFontSizes.xs))
            }
            .foregroundStyle(AppColors.textSecondary)
            .lineLimit(1)
            .padding(.horizontal, 8).padding(.vertical, 4)
            .background(AppColors.bgSubtle, in: Capsule())
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .popover(isPresented: $showBeanPopover, arrowEdge: .trailing) {
            BeanDevicePopoverView(store: store)
        }
    }

    private func navigationRow(_ dest: HostSection, sidebar: SidebarSlice) -> some View {
        let selected = dest == (HostSection(rawValue: sidebar.section)?.sidebarSection ?? .today)
        let count: Int? = switch dest {
        case .records: sidebar.recordCount
        case .tasks: sidebar.proposedTaskCount
        default: nil
        }
        return Button {
            store.send(.navigate(section: dest.rawValue))
        } label: {
            HStack(spacing: 10) {
                Image(systemName: dest.icon).frame(width: 18)
                Text(dest.title)
                    .lineLimit(1)
                    .layoutPriority(1)
                Spacer(minLength: 4)
                if let count {
                    Text("\(count)")
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(selected ? AppColors.accent : AppColors.textMuted)
                        .monospacedDigit()
                }
            }
            .font(.system(size: AppFontSizes.sm, weight: selected ? .medium : .regular))
            .foregroundStyle(selected ? AppColors.accent : AppColors.textSecondary)
            .padding(.horizontal, 12)
            .frame(maxWidth: .infinity, minHeight: 36, alignment: .leading)
            .background(selected ? AppColors.accentSoft : Color.clear, in: RoundedRectangle(cornerRadius: 6))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }
}

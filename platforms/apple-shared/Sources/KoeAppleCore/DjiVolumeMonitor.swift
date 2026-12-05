import Foundation

struct DjiMountedVolume: Sendable {
    let stableID: String?
    let transientID: String
    let label: String
    let mountURL: URL
}

public enum DjiVolumeScanner {
    static func scanMountedVolumes(_ mounted: [DjiMountedVolume]) -> [HostDjiVolumeDescriptor] {
        let byPath = Dictionary(grouping: mounted) { $0.mountURL.standardizedFileURL.path }
        let uniqueMounts = byPath.values.compactMap { matches in
            matches.min { $0.transientID < $1.transientID }
        }
        let byID = Dictionary(grouping: uniqueMounts.compactMap(\.stableID), by: { $0 })
        return uniqueMounts.map { volume in
            let uniqueID = volume.stableID.flatMap { byID[$0]?.count == 1 ? $0 : nil }
            return HostDjiVolumeDescriptor(
                volumeId: uniqueID ?? volume.transientID,
                label: volume.label, mountPath: volume.mountURL.path,
                isRemovable: true, relativeWavPaths: scanRelativeWavPaths(mountURL: volume.mountURL)
            )
        }.sorted { $0.volumeId < $1.volumeId }
    }

    public static func scanRelativeWavPaths(mountURL: URL, maxDepth: Int = 3, maxFiles: Int = .max) -> [String] {
        guard mountURL.isFileURL, maxDepth > 0, maxFiles > 0 else { return [] }
        let keys: Set<URLResourceKey> = [.isSymbolicLinkKey, .isDirectoryKey, .isRegularFileKey]
        guard let values = try? mountURL.resourceValues(forKeys: keys),
              values.isSymbolicLink == false, values.isDirectory == true else { return [] }
        var paths: [String] = []
        func scan(_ directory: URL, prefix: String, depth: Int) {
            guard depth <= maxDepth, paths.count < maxFiles,
                  let children = try? FileManager.default.contentsOfDirectory(
                      at: directory, includingPropertiesForKeys: Array(keys), options: []
                  ) else { return }
            for child in children.sorted(by: { $0.lastPathComponent < $1.lastPathComponent }) {
                guard paths.count < maxFiles else { break }
                guard let values = try? child.resourceValues(forKeys: keys), values.isSymbolicLink == false else { continue }
                let relative = prefix + child.lastPathComponent
                if values.isDirectory == true {
                    scan(child, prefix: relative + "/", depth: depth + 1)
                } else if values.isRegularFile == true, child.pathExtension.lowercased() == "wav" {
                    paths.append(relative)
                }
            }
        }
        scan(mountURL, prefix: "", depth: 1)
        return paths.sorted()
    }
}

#if os(macOS)
import DiskArbitration

public final class DjiVolumeMonitor: @unchecked Sendable {
    private let queue = DispatchQueue(label: "koe.dji.volumes")
    private let onVolumesChanged: @Sendable ([HostDjiVolumeDescriptor]) -> Void
    private var session: DASession?
    private var disks: [String: DADisk] = [:]
    private var transientIDs: [String: String] = [:]
    private var revision: UInt64 = 0
    private var lastVolumes: [HostDjiVolumeDescriptor] = []

    public init(onVolumesChanged: @escaping @Sendable ([HostDjiVolumeDescriptor]) -> Void) {
        self.onVolumesChanged = onVolumesChanged
    }

    public func start() {
        queue.sync {
            guard session == nil, let newSession = DASessionCreate(kCFAllocatorDefault) else { return }
            session = newSession
            let context = Unmanaged.passUnretained(self).toOpaque()
            DARegisterDiskAppearedCallback(newSession, nil, { disk, context in
                guard let context else { return }
                Unmanaged<DjiVolumeMonitor>.fromOpaque(context).takeUnretainedValue().update(disk)
            }, context)
            DARegisterDiskDisappearedCallback(newSession, nil, { disk, context in
                guard let context else { return }
                Unmanaged<DjiVolumeMonitor>.fromOpaque(context).takeUnretainedValue().remove(disk)
            }, context)
            DARegisterDiskDescriptionChangedCallback(newSession, nil, nil, { disk, _, context in
                guard let context else { return }
                Unmanaged<DjiVolumeMonitor>.fromOpaque(context).takeUnretainedValue().update(disk)
            }, context)
            DASessionSetDispatchQueue(newSession, queue)
        }
    }

    public func stop() {
        queue.sync {
            if let session { DASessionSetDispatchQueue(session, nil) }
            session = nil
            revision &+= 1
            disks.removeAll()
            transientIDs.removeAll()
            lastVolumes = []
        }
    }

    private func update(_ disk: DADisk) {
        guard session != nil, let name = DADiskGetBSDName(disk) else { return }
        let bsdName = String(cString: name)
        disks[bsdName] = disk
        if let description = DADiskCopyDescription(disk) as? [String: Any],
           description[kDADiskDescriptionVolumePathKey as String] == nil {
            transientIDs.removeValue(forKey: bsdName)
        }
        schedulePublish()
    }

    private func remove(_ disk: DADisk) {
        guard session != nil, let name = DADiskGetBSDName(disk) else { return }
        let bsdName = String(cString: name)
        disks.removeValue(forKey: bsdName)
        transientIDs.removeValue(forKey: bsdName)
        schedulePublish()
    }

    public func rescan(completion: @escaping @Sendable () -> Void = {}) {
        queue.async { [weak self] in
            guard let self, self.session != nil else { return }
            self.revision &+= 1
            self.publish()
            completion()
        }
    }

    private func schedulePublish() {
        revision &+= 1
        let current = revision
        queue.asyncAfter(deadline: .now() + .milliseconds(300)) { [weak self] in
            guard let self, self.revision == current, self.session != nil else { return }
            self.publish()
        }
    }

    private func publish() {
        let mounted = disks.compactMap { mountedVolume($0.value, bsdName: $0.key) }
        let volumes = DjiVolumeScanner.scanMountedVolumes(mounted)
        guard volumes != lastVolumes else { return }
        lastVolumes = volumes
        onVolumesChanged(volumes)
    }

    private static func uuidString(_ description: CFDictionary, key: CFString) -> String? {
        guard let raw = CFDictionaryGetValue(description, Unmanaged.passUnretained(key).toOpaque()) else { return nil }
        let object = Unmanaged<CFTypeRef>.fromOpaque(raw).takeUnretainedValue()
        guard CFGetTypeID(object) == CFUUIDGetTypeID() else { return nil }
        let uuid = Unmanaged<CFUUID>.fromOpaque(raw).takeUnretainedValue()
        return CFUUIDCreateString(nil, uuid) as String
    }

    private func mountedVolume(_ disk: DADisk, bsdName: String) -> DjiMountedVolume? {
        guard let rawDescription = DADiskCopyDescription(disk),
              let description = rawDescription as? [String: Any],
              description[kDADiskDescriptionMediaRemovableKey as String] as? Bool == true
                || description[kDADiskDescriptionMediaEjectableKey as String] as? Bool == true,
              description[kDADiskDescriptionDeviceInternalKey as String] as? Bool != true,
              description[kDADiskDescriptionVolumeNetworkKey as String] as? Bool != true,
              let mount = description[kDADiskDescriptionVolumePathKey as String] as? URL,
              mount.path != "/", mount.path.hasPrefix("/Volumes/") else { return nil }
        let label = description[kDADiskDescriptionVolumeNameKey as String] as? String ?? mount.lastPathComponent
        let uuid = (try? mount.resourceValues(forKeys: [.volumeUUIDStringKey]))?.volumeUUIDString
            ?? Self.uuidString(rawDescription, key: kDADiskDescriptionVolumeUUIDKey)
            ?? Self.uuidString(rawDescription, key: kDADiskDescriptionMediaUUIDKey)
        let fallback = transientIDs[bsdName] ?? "transient:" + UUID().uuidString
        transientIDs[bsdName] = fallback
        return DjiMountedVolume(stableID: uuid.flatMap { $0.isEmpty ? nil : $0 },
                                transientID: fallback, label: label, mountURL: mount)
    }
}
#endif

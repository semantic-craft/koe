import Foundation

public enum DjiVolumeScanner {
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

    private func schedulePublish() {
        revision &+= 1
        let current = revision
        queue.asyncAfter(deadline: .now() + .milliseconds(300)) { [weak self] in
            guard let self, self.revision == current, self.session != nil else { return }
            let volumes = self.disks.compactMap { self.descriptor($0.value, bsdName: $0.key) }
                .sorted { $0.volumeId < $1.volumeId }
            guard volumes != self.lastVolumes else { return }
            self.lastVolumes = volumes
            self.onVolumesChanged(volumes)
        }
    }

    private static func uuidString(_ description: CFDictionary, key: CFString) -> String? {
        guard let raw = CFDictionaryGetValue(description, Unmanaged.passUnretained(key).toOpaque()) else { return nil }
        let object = Unmanaged<CFTypeRef>.fromOpaque(raw).takeUnretainedValue()
        guard CFGetTypeID(object) == CFUUIDGetTypeID() else { return nil }
        let uuid = Unmanaged<CFUUID>.fromOpaque(raw).takeUnretainedValue()
        return CFUUIDCreateString(nil, uuid) as String
    }

    private func descriptor(_ disk: DADisk, bsdName: String) -> HostDjiVolumeDescriptor? {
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
        // A BSD name can be reused by another disk. Never persist it as the identity.
        let identity: String
        if let uuid, !uuid.isEmpty {
            identity = uuid
        } else if let transientID = transientIDs[bsdName] {
            identity = transientID
        } else {
            identity = "transient:" + UUID().uuidString
            transientIDs[bsdName] = identity
        }
        let paths = DjiVolumeScanner.scanRelativeWavPaths(mountURL: mount)
        return HostDjiVolumeDescriptor(volumeId: identity, label: label, mountPath: mount.path,
                                       isRemovable: true, relativeWavPaths: paths)
    }
}
#endif

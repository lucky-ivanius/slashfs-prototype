/// Whether one of the user's Drives is mounted on this Mac, and what its mount says.
public enum DriveMount: Sendable, Equatable {
    /// It isn't mounted here.
    case notMounted
    /// It is mounted at `mountpoint`, and no status has been read yet.
    case mounted(mountpoint: String)
    /// It is mounted at `mountpoint`, and its mount reported `status`.
    case reporting(mountpoint: String, status: DriveStatus)
    /// It is mounted at `mountpoint`, but its server isn't answering.
    case notAnswering(mountpoint: String)
}

extension StatusState {
    /// Whether `drive` is mounted, and what its mount says.
    ///
    /// Once the status has been read, it decides, since it is newer than the listing of
    /// Drives: the mount at the Drive's listed mountpoint, or else an answering mount of a
    /// Drive with its name, as one mounted after the listing is. Until then, the listing
    /// decides.
    public func mount(of drive: Drive) -> DriveMount {
        guard case .read(let mounts) = self else {
            return drive.mountpoint.map { .mounted(mountpoint: $0) } ?? .notMounted
        }
        let mount =
            mounts.first { $0.mountpoint == drive.mountpoint }
            ?? mounts.first { $0.status?.name == drive.name }
        return mount?.mount ?? .notMounted
    }
}

extension MountedDrive {
    /// This mount, as one of the user's Drives' mounts.
    public var mount: DriveMount {
        guard let status else { return .notAnswering(mountpoint: mountpoint) }
        return .reporting(mountpoint: mountpoint, status: status)
    }
}

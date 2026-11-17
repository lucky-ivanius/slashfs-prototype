/// The 0G network the CLI works on. Each App build is fixed to one (ADR-0013).
public enum Network: String, Sendable {
    /// 0G-Galileo testnet, for debug builds.
    case galileo
    /// 0G mainnet, for release builds.
    case mainnet
}

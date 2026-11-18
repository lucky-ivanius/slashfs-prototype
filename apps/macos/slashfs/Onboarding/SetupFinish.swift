/// How onboarding's setup ended.
enum SetupFinish: Equatable {
    /// slashfs was set up on this Mac, with a first Drive called `name`.
    case madeDrive(name: String)
    /// The Master Key was put back from the Recovery Phrase.
    case recovered
}

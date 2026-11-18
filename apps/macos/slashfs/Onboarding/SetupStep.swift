/// Where onboarding is once this Mac is signed in.
enum SetupStep: Equatable {
    /// Choosing between setting slashfs up and entering a Recovery Phrase.
    case choosing
    /// Typing the Recovery Phrase.
    case recovering
    /// Done.
    case finished(SetupFinish)
}

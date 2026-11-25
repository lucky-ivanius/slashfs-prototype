import AppKit
import SlashfsKit
import SwiftUI

/// The setup window: one step of setting slashfs up at a time, as `MenuModel` says (SPEC
/// §5.8, ADR-0019). It shows nothing about the Recovery Key unless it needs one. It closes
/// itself once this Mac is set up.
struct OnboardingView: View {
    static let windowID = "onboarding"

    let model: MenuModel

    @Environment(\.dismissWindow) private var dismissWindow
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Image(.logo)
                .resizable()
                .scaledToFit()
                .frame(height: 18)
                .accessibilityLabel(Text(verbatim: "slashfs"))
                .padding(.bottom, 32)
            ZStack(alignment: .topLeading) {
                step
                    .id(stepKey)
                    .transition(transition)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        }
        .padding(.horizontal, 40)
        .padding(.top, 40)
        .padding(.bottom, 28)
        .frame(width: 540, height: 600, alignment: .topLeading)
        .background(Brand.ground)
        .foregroundStyle(Brand.ink)
        .tint(Brand.lime)
        .preferredColorScheme(.dark)
        .animation(reduceMotion ? .easeOut(duration: 0.2) : Brand.stepChange, value: stepKey)
        // Screen sharing and screenshots leave out the window while the Recovery Key is typed.
        .background(WindowSharing(hidesWindow: model.onboarding == .enterRecoveryKey))
        .onChange(of: model.onboarding == nil) { _, isSetUp in
            if isSetUp { dismissWindow(id: Self.windowID) }
        }
    }

    @ViewBuilder private var step: some View {
        switch model.onboarding {
        case .signIn: SignInStep(model: model)
        case .nameDrive: NameDriveStep(model: model)
        case .enterRecoveryKey: EnterRecoveryKeyStep(model: model)
        case .pickDrives(let drives): PickDrivesStep(model: model, drives: drives)
        case .networkPrompt: NetworkPromptStep(model: model)
        case .opening: OpeningStep(model: model)
        case .cantContinue: CantContinueStep(model: model)
        case nil: SetUpStep()
        }
    }

    /// The new step rises 8pt as it fades in; the old one only fades. Reduced motion keeps
    /// the fade.
    private var transition: AnyTransition {
        reduceMotion
            ? .opacity
            : .asymmetric(insertion: .opacity.combined(with: .offset(y: 8)), removal: .opacity)
    }

    /// Which step shows, without its details, so only a change of step animates.
    private var stepKey: String {
        switch model.onboarding {
        case .signIn: "signIn"
        case .nameDrive: "nameDrive"
        case .enterRecoveryKey: "enterRecoveryKey"
        case .pickDrives: "pickDrives"
        case .networkPrompt: "networkPrompt"
        case .opening: "opening"
        case .cantContinue: "cantContinue"
        case nil: "setUp"
        }
    }
}

// MARK: - The layout every step shares

/// A heading, a lead under it, the step's content, and its buttons at the bottom right,
/// the main one last.
private struct StepLayout<Content: View, Actions: View>: View {
    let title: String
    var lead: String?
    @ViewBuilder var content: Content
    @ViewBuilder var actions: Actions

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Text(title)
                .font(.system(size: 26, weight: .bold))
                .tracking(-0.5)
                .accessibilityAddTraits(.isHeader)
            if let lead {
                Text(lead)
                    .font(.system(size: 14))
                    .lineSpacing(3)
                    .foregroundStyle(Brand.ash)
                    .frame(maxWidth: 440, alignment: .leading)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(.top, 10)
            }
            content
                .padding(.top, 24)
            Spacer(minLength: 16)
            HStack(spacing: 12) {
                Spacer()
                actions
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
    }
}

/// The step's problem, if it has one.
private struct StepProblem: View {
    let problem: SetupProblem?

    var body: some View {
        if let problem {
            ProblemText(problem)
                .padding(.top, 14)
        }
    }
}

// MARK: - The steps

private struct SignInStep: View {
    let model: MenuModel

    var body: some View {
        StepLayout(
            title: String(localized: "Sign in to slashfs"),
            lead: String(
                localized:
                    "slashfs signs you in in your browser. Only invited accounts can sign in for now.")
        ) {
            if model.signIn == .waitingForBrowser {
                HStack(spacing: 10) {
                    ProgressView().controlSize(.small)
                    Text("Finish signing in in your browser…")
                        .font(.system(size: 13))
                        .foregroundStyle(Brand.ash)
                }
            }
            let lines = model.problemLines
            if let title = lines.first {
                ProblemText(title: title, detail: lines.dropFirst().first)
            }
        } actions: {
            if model.signIn == .waitingForBrowser {
                Button("Cancel") { model.cancelSignIn() }
                    .buttonStyle(.outline)
                    .keyboardShortcut(.cancelAction)
            } else {
                Button("Sign In with Browser") { Task { await model.startSignIn() } }
                    .buttonStyle(.primary)
                    .keyboardShortcut(.defaultAction)
            }
        }
    }
}

private struct NameDriveStep: View {
    let model: MenuModel
    @State private var name = String(localized: "Drive")
    @FocusState private var isFocused: Bool

    var body: some View {
        StepLayout(
            title: String(localized: "Name your first Drive"),
            lead: String(
                localized:
                    "It shows in Finder by this name, in the slashfs folder in your home folder. You can make more Drives from the menu later.")
        ) {
            TextField(String(localized: "Name"), text: $name)
                .modifier(BrandFieldStyle(isFocused: isFocused))
                .focused($isFocused)
                .onSubmit(create)
                .disabled(model.onboardingIsBusy)
            StepProblem(problem: model.onboardingProblem)
        } actions: {
            Button(action: create) {
                BusyLabel(title: String(localized: "Create Drive"), isBusy: model.onboardingIsBusy)
            }
            .buttonStyle(.primary)
            .keyboardShortcut(.defaultAction)
            .disabled(model.onboardingIsBusy || !MenuModel.hasName(name))
        }
        .onAppear { isFocused = true }
    }

    private func create() {
        Task { await model.createFirstDrive(named: name) }
    }
}

private struct EnterRecoveryKeyStep: View {
    let model: MenuModel
    @State private var recoveryKey = ""
    @FocusState private var isFocused: Bool

    var body: some View {
        StepLayout(
            title: String(localized: "Enter your Recovery Key"),
            lead: String(
                localized:
                    "Your account is set up on another Mac, and this Mac doesn’t have its Master Key. Type or paste your Recovery Key: the 24 words, or the code.")
        ) {
            TextEditor(text: $recoveryKey)
                .font(.system(size: 14))
                .autocorrectionDisabled()
                .scrollContentBackground(.hidden)
                .focused($isFocused)
                .padding(8)
                .frame(height: 112)
                .background(Brand.lifted, in: .rect(cornerRadius: 6))
                .overlay { FieldBorder(isFocused: isFocused) }
                .disabled(model.onboardingIsBusy)
                .accessibilityLabel(Text("Recovery Key"))
            Text("If your other Mac uses iCloud Keychain with the same Apple Account, the key can arrive here by itself.")
                .font(.system(size: 12))
                .foregroundStyle(Brand.ash)
                .fixedSize(horizontal: false, vertical: true)
                .padding(.top, 8)
            StepProblem(problem: model.onboardingProblem)
        } actions: {
            Button("Check Again") { Task { await model.checkForMasterKeyAgain() } }
                .buttonStyle(.outline)
                .disabled(model.onboardingIsBusy)
            Button {
                Task { await model.recover(recoveryKey: recoveryKey) }
            } label: {
                BusyLabel(title: String(localized: "Open My Drives"), isBusy: model.onboardingIsBusy)
            }
            .buttonStyle(.primary)
            .keyboardShortcut(.defaultAction)
            .disabled(
                model.onboardingIsBusy
                    || recoveryKey.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        }
        .onAppear { isFocused = true }
    }
}

private struct PickDrivesStep: View {
    let model: MenuModel
    let drives: [DriveInfo]

    var body: some View {
        StepLayout(
            title: String(localized: "Choose Drives for this Mac"),
            lead: String(
                localized:
                    "Each Drive you choose mounts now, and again whenever slashfs starts. You can change this in the menu later.")
        ) {
            ScrollView {
                VStack(spacing: 0) {
                    ForEach(drives, id: \.id) { drive in
                        Toggle(
                            isOn: Binding(
                                get: { model.pickedDrives.contains(drive.id) },
                                set: { model.setPicked(drive.id, $0) })
                        ) {
                            Text(verbatim: drive.name).font(.system(size: 14))
                        }
                        .toggleStyle(.checkbox)
                        .frame(maxWidth: .infinity, minHeight: 40, alignment: .leading)
                        .overlay(alignment: .top) {
                            Rectangle().fill(Brand.hairline).frame(height: 1)
                        }
                    }
                }
                .overlay(alignment: .bottom) {
                    Rectangle().fill(Brand.hairline).frame(height: 1)
                }
            }
            .frame(maxHeight: 220)
        } actions: {
            Button("Continue") { model.confirmPicked() }
                .buttonStyle(.primary)
                .keyboardShortcut(.defaultAction)
                .disabled(model.pickedDrives.isEmpty)
        }
    }
}

private struct NetworkPromptStep: View {
    let model: MenuModel

    var body: some View {
        StepLayout(
            title: String(localized: "macOS asks once per app"),
            lead: String(
                localized:
                    "macOS treats a Drive as a network volume. The first time an app other than Finder opens a file on it, macOS asks if that app may access files on a network volume. Choose Allow. The app waits until you answer.")
        ) {
            NetworkVolumeAlert()
                .frame(maxWidth: .infinity)
        } actions: {
            Button("Mount and Open in Finder") {
                Task { await model.continuePastNetworkPrompt() }
            }
            .buttonStyle(.primary)
            .keyboardShortcut(.defaultAction)
        }
    }
}

/// The prompt macOS shows, drawn light as macOS draws it, so the user knows it when it
/// comes. It is a picture: nothing in it can be pressed.
private struct NetworkVolumeAlert: View {
    private let alertInk = Color(white: 0.1)
    private let alertGrey = Color(white: 0.45)

    var body: some View {
        VStack(spacing: 10) {
            Image(nsImage: NSWorkspace.shared.icon(forFile: "/System/Applications/Preview.app"))
                .resizable()
                .frame(width: 48, height: 48)
            Text("“Preview” would like to access files on a network volume.")
                .font(.system(size: 13, weight: .bold))
                .foregroundStyle(alertInk)
                .multilineTextAlignment(.center)
            Text("You can change this later in Privacy & Security settings.")
                .font(.system(size: 11))
                .foregroundStyle(alertGrey)
                .multilineTextAlignment(.center)
            HStack(spacing: 8) {
                Text("Don’t Allow")
                    .frame(maxWidth: .infinity, minHeight: 24)
                    .foregroundStyle(alertInk)
                    .background(Color(white: 0.88), in: .rect(cornerRadius: 6))
                Text("Allow")
                    .frame(maxWidth: .infinity, minHeight: 24)
                    .foregroundStyle(.white)
                    .background(Color(red: 0, green: 0.48, blue: 1), in: .rect(cornerRadius: 6))
            }
            .font(.system(size: 13))
            .padding(.top, 4)
        }
        .padding(16)
        .frame(width: 260)
        .background(Color(white: 0.96), in: .rect(cornerRadius: 14))
        .shadow(color: .black.opacity(0.5), radius: 24, y: 12)
        .environment(\.colorScheme, .light)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(
            Text("The macOS prompt: “Preview” would like to access files on a network volume. Don’t Allow, or Allow."))
    }
}

private struct OpeningStep: View {
    let model: MenuModel

    var body: some View {
        StepLayout(
            title: String(localized: "Mounting"),
            lead: String(localized: "Finder opens each Drive once it’s mounted.")
        ) {
            if model.onboardingProblem == nil {
                ProgressView().controlSize(.small)
            }
            StepProblem(problem: model.onboardingProblem)
        } actions: {
            if model.onboardingProblem != nil {
                Button("Try Again") { Task { await model.continuePastNetworkPrompt() } }
                    .buttonStyle(.primary)
                    .keyboardShortcut(.defaultAction)
            }
        }
    }
}

private struct CantContinueStep: View {
    let model: MenuModel

    var body: some View {
        StepLayout(title: String(localized: "Setup can’t go on yet")) {
            StepProblem(problem: model.onboardingProblem)
        } actions: {
            Button {
                Task { await model.retryOnboarding() }
            } label: {
                BusyLabel(title: String(localized: "Try Again"), isBusy: model.onboardingIsBusy)
            }
            .buttonStyle(.primary)
            .keyboardShortcut(.defaultAction)
            .disabled(model.onboardingIsBusy)
        }
    }
}

/// What the window shows for the moment before it closes.
private struct SetUpStep: View {
    var body: some View {
        StepLayout(title: String(localized: "This Mac is set up")) {
            EmptyView()
        } actions: {
            EmptyView()
        }
    }
}

import AppKit
import SlashfsKit
import SwiftUI

/// The setup window: one step of setting slashfs up at a time, as `MenuModel` says (SPEC
/// §5.8). It closes itself once this Mac is set up.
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
        // Screen sharing and screenshots leave out the window while it shows the phrase.
        .background(WindowSharing(hidesWindow: showsPhrase))
        .onChange(of: model.onboarding == nil) { _, isSetUp in
            if isSetUp { dismissWindow(id: Self.windowID) }
        }
    }

    @ViewBuilder private var step: some View {
        switch model.onboarding {
        case .signIn: SignInStep(model: model)
        case .choose: ChooseStep(model: model)
        case .nameDrive: NameDriveStep(model: model)
        case .recoveryPhrase(let words): RecoveryPhraseStep(model: model, words: words)
        case .retype(let positions): RetypeStep(model: model, positions: positions)
        case .enterPhrase: EnterPhraseStep(model: model)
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

    private var showsPhrase: Bool {
        switch model.onboarding {
        case .recoveryPhrase, .retype: true
        default: false
        }
    }

    /// Which step shows, without its details, so only a change of step animates.
    private var stepKey: String {
        switch model.onboarding {
        case .signIn: "signIn"
        case .choose: "choose"
        case .nameDrive: "nameDrive"
        case .recoveryPhrase: "recoveryPhrase"
        case .retype: "retype"
        case .enterPhrase: "enterPhrase"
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

private struct ChooseStep: View {
    let model: MenuModel

    var body: some View {
        StepLayout(
            title: String(localized: "Set up this Mac"),
            lead: String(
                localized:
                    "Make your first Drive, or open the Drives you already use on another Mac.")
        ) {
            VStack(spacing: 10) {
                ChoiceCard(
                    symbol: "plus.square.on.square",
                    title: String(localized: "Create a Drive"),
                    detail: String(localized: "This is the first Mac you use slashfs on.")
                ) { model.chooseCreate() }
                ChoiceCard(
                    symbol: "key",
                    title: String(localized: "Enter Recovery Phrase"),
                    detail: String(localized: "You already use slashfs on another Mac.")
                ) { model.chooseRecover() }
            }
            StepProblem(problem: model.onboardingProblem)
        } actions: {
            EmptyView()
        }
    }
}

/// One of the two ways on from the choice: a raised card that goes on when pressed.
private struct ChoiceCard: View {
    let symbol: String
    let title: String
    let detail: String
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            HStack(spacing: 14) {
                Image(systemName: symbol)
                    .font(.system(size: 18, weight: .regular))
                    .foregroundStyle(Brand.ink)
                    .frame(width: 28)
                VStack(alignment: .leading, spacing: 3) {
                    Text(title).font(.system(size: 15, weight: .semibold))
                    Text(detail).font(.system(size: 13)).foregroundStyle(Brand.ash)
                }
                Spacer()
                Image(systemName: "chevron.right")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(Brand.ash)
            }
            .padding(.horizontal, 18)
            .padding(.vertical, 16)
        }
        .buttonStyle(CardButtonStyle())
    }
}

private struct CardButtonStyle: ButtonStyle {
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var isHovered = false

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .foregroundStyle(Brand.ink)
            .background(Brand.lifted, in: .rect(cornerRadius: 8))
            .overlay {
                RoundedRectangle(cornerRadius: 8)
                    .fill(isHovered || configuration.isPressed ? Brand.hoverVeil : .clear)
                RoundedRectangle(cornerRadius: 8).strokeBorder(Brand.hairline, lineWidth: 1)
            }
            .contentShape(.rect(cornerRadius: 8))
            .scaleEffect(configuration.isPressed && !reduceMotion ? 0.98 : 1)
            .animation(reduceMotion ? nil : Brand.easeOut, value: configuration.isPressed)
            .onHover { isHovered = $0 }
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
            Button("Back") { model.goBack() }
                .buttonStyle(.outline)
                .disabled(model.onboardingIsBusy)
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

private struct RecoveryPhraseStep: View {
    let model: MenuModel
    let words: [String]

    var body: some View {
        StepLayout(
            title: String(localized: "Write down your Recovery Phrase"),
            lead: String(
                localized:
                    "These 24 words are the only way to open your Drives on another Mac, or on this one if it loses your Master Key. Write them on paper and keep it somewhere safe. slashfs won’t show them again once setup is done.")
        ) {
            PhraseGrid(words: words)
        } actions: {
            Button("I’ve Written It Down") { model.wroteDownPhrase() }
                .buttonStyle(.primary)
                .keyboardShortcut(.defaultAction)
        }
    }
}

/// The phrase in four columns, read across, each word with its number in mono.
private struct PhraseGrid: View {
    let words: [String]

    private let columns = Array(repeating: GridItem(.flexible(), spacing: 8, alignment: .leading), count: 4)

    var body: some View {
        LazyVGrid(columns: columns, alignment: .leading, spacing: 12) {
            ForEach(Array(words.enumerated()), id: \.offset) { index, word in
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Text(verbatim: "\(index + 1)")
                        .font(.system(size: 12, design: .monospaced))
                        .monospacedDigit()
                        .foregroundStyle(Brand.ash)
                        .frame(width: 18, alignment: .trailing)
                    Text(verbatim: word)
                        .font(.system(size: 14, weight: .medium))
                }
                .accessibilityElement(children: .combine)
            }
        }
        .padding(18)
        .background(Brand.lifted, in: .rect(cornerRadius: 8))
        .overlay { RoundedRectangle(cornerRadius: 8).strokeBorder(Brand.hairline, lineWidth: 1) }
    }
}

private struct RetypeStep: View {
    let model: MenuModel
    let positions: [Int]
    @State private var typed: [String]
    @FocusState private var focused: Int?

    init(model: MenuModel, positions: [Int]) {
        self.model = model
        self.positions = positions
        _typed = State(initialValue: Array(repeating: "", count: positions.count))
    }

    var body: some View {
        StepLayout(
            title: String(localized: "Check your copy"),
            lead: String(localized: "Type these words from the Recovery Phrase you wrote down.")
        ) {
            VStack(alignment: .leading, spacing: 10) {
                ForEach(Array(positions.enumerated()), id: \.offset) { index, position in
                    HStack(spacing: 14) {
                        Text("Word \(Text(verbatim: "\(position + 1)").font(.system(size: 13, design: .monospaced)))")
                            .font(.system(size: 13))
                            .foregroundStyle(Brand.ash)
                            .frame(width: 70, alignment: .leading)
                        TextField(String(localized: "Word \(position + 1)"), text: $typed[index])
                            .modifier(BrandFieldStyle(isFocused: focused == index))
                            .focused($focused, equals: index)
                            .autocorrectionDisabled()
                            .onSubmit { submit(from: index) }
                    }
                }
            }
            .frame(maxWidth: 340)
            StepProblem(problem: model.onboardingProblem)
        } actions: {
            Button("Show Phrase Again") { model.goBack() }
                .buttonStyle(.outline)
            Button("Continue") { model.confirmRetyped(typed) }
                .buttonStyle(.primary)
                .keyboardShortcut(.defaultAction)
                .disabled(!typed.allSatisfy(MenuModel.hasName))
        }
        .onAppear { focused = 0 }
    }

    /// Return moves to the next word, and on the last one checks them.
    private func submit(from index: Int) {
        if index + 1 < positions.count {
            focused = index + 1
        } else {
            model.confirmRetyped(typed)
        }
    }
}

private struct EnterPhraseStep: View {
    let model: MenuModel
    @State private var phrase = ""
    @FocusState private var isFocused: Bool

    private var wordCount: Int {
        phrase.split(whereSeparator: \.isWhitespace).count
    }

    var body: some View {
        StepLayout(
            title: String(localized: "Enter your Recovery Phrase"),
            lead: String(
                localized:
                    "Type the 24 words you wrote down when you set up your first Mac, in order, with spaces between them.")
        ) {
            VStack(alignment: .trailing, spacing: 6) {
                TextEditor(text: $phrase)
                    .font(.system(size: 14))
                    .autocorrectionDisabled()
                    .scrollContentBackground(.hidden)
                    .focused($isFocused)
                    .padding(8)
                    .frame(height: 128)
                    .background(Brand.lifted, in: .rect(cornerRadius: 6))
                    .overlay { FieldBorder(isFocused: isFocused) }
                    .disabled(model.onboardingIsBusy)
                    .accessibilityLabel(Text("Recovery Phrase"))
                Text("\(Text(verbatim: "\(wordCount)").font(.system(size: 12, design: .monospaced))) of 24 words")
                    .font(.system(size: 12))
                    .foregroundStyle(Brand.ash)
            }
            StepProblem(problem: model.onboardingProblem)
        } actions: {
            Button("Back") { model.goBack() }
                .buttonStyle(.outline)
                .disabled(model.onboardingIsBusy)
            Button {
                Task { await model.recover(phrase: phrase) }
            } label: {
                BusyLabel(title: String(localized: "Open My Drives"), isBusy: model.onboardingIsBusy)
            }
            .buttonStyle(.primary)
            .keyboardShortcut(.defaultAction)
            .disabled(model.onboardingIsBusy || wordCount == 0)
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

// MARK: - The window

/// Keeps the window out of screenshots and screen sharing while `hidesWindow`.
private struct WindowSharing: NSViewRepresentable {
    let hidesWindow: Bool

    func makeNSView(context: Context) -> SharingView { SharingView() }

    func updateNSView(_ view: SharingView, context: Context) {
        view.hidesWindow = hidesWindow
    }

    final class SharingView: NSView {
        var hidesWindow = false {
            didSet { apply() }
        }

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            apply()
        }

        private func apply() {
            window?.sharingType = hidesWindow ? .none : .readOnly
        }
    }
}

import LyrebirdCore
import SwiftUI

struct SignInView: View {
    @Environment(AppModel.self) private var app
    @AppStorage("server") private var server = ""
    @AppStorage("user") private var user = ""
    @State private var password = ""
    @State private var working = false
    @State private var failure: String?
    @FocusState private var focus: Field?

    private enum Field {
        case server, user, password
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 28) {
            VStack(alignment: .leading, spacing: 8) {
                Text("Lyrebird")
                    .font(.figtree(.hero, .display))
                Text("Your Jellyfin library, as it was recorded.")
                    .font(.figtree(.lead))
                    .foregroundStyle(Palette.ink2)
            }
            VStack(alignment: .leading, spacing: 14) {
                field("Server", text: $server, prompt: "music.example.com", field: .server)
                    .textContentType(.URL)
                field("User name", text: $user, prompt: "", field: .user)
                    .textContentType(.username)
                VStack(alignment: .leading, spacing: 6) {
                    Eyebrow("Password")
                    SecureField("", text: $password)
                        .textContentType(.password)
                        .focused($focus, equals: .password)
                        .modifier(Entry())
                        .accessibilityLabel("Password")
                }
            }
            if let failure {
                Label(failure, systemImage: "exclamationmark.circle")
                    .font(.figtree(.body, .medium))
                    .foregroundStyle(Palette.danger)
                    .fixedSize(horizontal: false, vertical: true)
            }
            Button(action: signIn) {
                HStack {
                    Text(working ? "Signing in…" : "Sign In")
                    if working { ProgressView().controlSize(.small) }
                }
                .frame(maxWidth: .infinity)
            }
            .buttonStyle(.glassProminent)
            .controlSize(.extraLarge)
            .font(.figtree(.lead, .semibold))
            .disabled(working || server.isEmpty || user.isEmpty)
        }
        .frame(width: 360)
        .onSubmit(signIn)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .onAppear { focus = server.isEmpty ? .server : user.isEmpty ? .user : .password }
    }

    private func field(_ label: String, text: Binding<String>, prompt: String, field: Field) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Eyebrow(label)
            TextField("", text: text, prompt: Text(prompt).foregroundStyle(Palette.ink3))
                .autocorrectionDisabled()
                .focused($focus, equals: field)
                .modifier(Entry())
                .accessibilityLabel(label)
        }
    }

    private struct Entry: ViewModifier {
        func body(content: Content) -> some View {
            content
                .textFieldStyle(.plain)
                .font(.figtree(.lead))
                .padding(.horizontal, 12)
                .padding(.vertical, 10)
                .background(Palette.surface, in: .rect(cornerRadius: Radius.medium))
                .overlay { RoundedRectangle(cornerRadius: Radius.medium).strokeBorder(Palette.line) }
        }
    }

    private func signIn() {
        guard !working, !server.isEmpty, !user.isEmpty else { return }
        working = true
        failure = nil
        Task {
            defer { working = false }
            do {
                try await app.signIn(address: server, user: user, password: password)
            } catch {
                failure = error.localizedDescription
                focus = .password
            }
        }
    }
}

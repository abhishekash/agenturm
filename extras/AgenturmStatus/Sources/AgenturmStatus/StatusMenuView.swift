import SwiftUI
import AgenturmStatusCore

struct MenuBarLabel: View {
    @ObservedObject var model: CompanionModel

    var body: some View {
        HStack(spacing: 4) {
            Image(systemName: model.state.menuBarSymbolName)
            if let badge = model.state.attentionBadge {
                Text(badge).monospacedDigit()
            }
        }
        .accessibilityLabel(model.state.accessibilityLabel)
    }
}

struct StatusMenuView: View {
    @ObservedObject var model: CompanionModel

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                Image(systemName: model.state.menuBarSymbolName)
                    .accessibilityHidden(true)
                Text(model.state.displayTitle)
                    .font(.headline)
            }
            if let detail = model.state.detailText {
                Text(detail)
                    .font(.callout)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if let summary = model.state.summary {
                VStack(alignment: .leading, spacing: 4) {
                    ForEach(StatusFormatter.summaryLines(summary), id: \.self) { line in
                        Text(line)
                            .font(.callout)
                            .foregroundStyle(.primary)
                    }
                }
                .accessibilityElement(children: .combine)
            }
            if let message = model.actionMessage {
                Text(message)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            Divider()
            Button("Open Cockpit") {
                model.openCockpit()
            }
            .keyboardShortcut("o", modifiers: .command)
            .disabled(!model.canOpenCockpit)

            Button("Refresh") {
                model.refresh()
            }
            .keyboardShortcut("r", modifiers: .command)

            Button("Quit Agenturm Status") {
                model.quit()
            }
            .keyboardShortcut("q", modifiers: .command)
        }
        .padding(14)
        .frame(width: 300, alignment: .leading)
        .fixedSize(horizontal: false, vertical: true)
        .onAppear {
            model.menuOpened()
        }
        .onDisappear {
            model.menuClosed()
        }
    }
}

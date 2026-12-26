import SwiftUI

struct FilesView: View {
    @Bindable var store: AppStore

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                Button {
                    store.navigateUp()
                } label: {
                    Image(systemName: "chevron.left")
                }
                .buttonStyle(.borderless)
                .disabled(store.currentPath == "/")
                .help("Go Up")

                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 4) {
                        let crumbs = pathBreadcrumbs(store.currentPath)
                        ForEach(Array(crumbs.enumerated()), id: \.element.id) { index, crumb in
                            if index > 0 {
                                Image(systemName: "chevron.right")
                                    .font(.caption2)
                                    .foregroundStyle(.tertiary)
                            }
                            Button(crumb.label) {
                                store.navigate(to: crumb.path)
                            }
                            .buttonStyle(.borderless)
                            .fontWeight(index == crumbs.count - 1 ? .semibold : .regular)
                        }
                    }
                }

                Spacer()

                Picker("Filter", selection: $store.fileFilter) {
                    ForEach(FileFilter.allCases) { filter in
                        Text(filter.label).tag(filter)
                    }
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .frame(maxWidth: 360)
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 8)

            Divider()

            if !store.connected {
                ContentUnavailableView(
                    "Disconnected",
                    systemImage: "icloud.slash",
                    description: Text(store.statusBanner)
                )
            } else if store.filteredEntries.isEmpty {
                ContentUnavailableView(
                    store.entries.isEmpty ? "Folder is Empty" : "No Matching Files",
                    systemImage: "folder",
                    description: Text(
                        store.entries.isEmpty
                            ? "No synced items in this directory yet."
                            : "Try adjusting your search query or filter."
                    )
                )
            } else {
                List(store.filteredEntries) { node in
                    fileRow(node)
                        .contentShape(Rectangle())
                        .onTapGesture {
                            if node.kind.isDirectory {
                                store.navigate(to: node.path)
                            }
                        }
                }
                .listStyle(.inset)
            }
        }
    }

    private func fileRow(_ node: NodeSummary) -> some View {
        HStack(spacing: 12) {
            Image(systemName: symbolName(for: node.kind))
                .foregroundStyle(node.kind.isDirectory ? Color.accentColor : Color.secondary)
                .frame(width: 20)

            VStack(alignment: .leading, spacing: 2) {
                Text(node.name)
                    .fontWeight(node.kind.isDirectory ? .medium : .regular)
                    .lineLimit(1)
                Text(subtitle(for: node))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            Spacer()

            statePill(node.localState)

            if node.kind == .file || node.kind == .folder {
                Button(node.pinned ? "Unpin" : "Pin") {
                    store.togglePin(node: node)
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
            }

            if node.kind.isDirectory {
                Image(systemName: "chevron.right")
                    .font(.caption)
                    .foregroundStyle(.tertiary)
            }
        }
        .padding(.vertical, 2)
    }

    private func symbolName(for kind: NodeKind) -> String {
        switch kind {
        case .folder, .virtualFolder: return "folder.fill"
        case .googleDocStub: return "doc.text"
        case .shortcut: return "link"
        case .file: return "doc"
        }
    }

    private func subtitle(for node: NodeSummary) -> String {
        var parts: [String] = []
        switch node.kind {
        case .folder: parts.append("Folder")
        case .virtualFolder: parts.append("Virtual Folder")
        case .googleDocStub: parts.append("Google Doc")
        case .shortcut: parts.append("Shortcut")
        case .file: parts.append(formatBytes(node.size))
        }
        if node.readOnly {
            parts.append("Read-only")
        }
        return parts.joined(separator: " · ")
    }

    private func statePill(_ state: LocalState) -> some View {
        let color: Color = {
            switch state {
            case .pinned: return .green
            case .cached, .syncing: return .accentColor
            case .cloudOnly: return .secondary
            case .dirty: return .orange
            case .conflict: return .red
            }
        }()
        return Text(state.label)
            .font(.caption2.weight(.semibold))
            .foregroundStyle(color)
            .padding(.horizontal, 8)
            .padding(.vertical, 2)
            .background(color.opacity(0.14), in: Capsule())
    }
}

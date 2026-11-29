// ClipSync Share extension: adds "ClipSync" to the macOS Share menu.
//
// It does no networking itself. It hands the shared files and folders to
// ClipSync.app (the app it's embedded in) exactly like "Open With →
// ClipSync"; the app then asks which device to send them to. The extension is sandboxed (all app
// extensions must be); the app is not, so it can read the files it's given.
import Cocoa
import UniformTypeIdentifiers

@objc(ShareViewController)
final class ShareViewController: NSViewController {
    override func loadView() {
        // Nothing to show: the hand-off takes a fraction of a second, and the
        // app shows its "Send to…" picker, then progress.
        view = NSView(frame: NSRect(x: 0, y: 0, width: 1, height: 1))
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        Task { @MainActor in await self.handOff() }
    }

    @MainActor
    private func handOff() async {
        let items = extensionContext?.inputItems as? [NSExtensionItem] ?? []
        var urls: [URL] = []
        for item in items {
            for provider in item.attachments ?? [] {
                if let url = await Self.fileURL(from: provider) {
                    urls.append(url)
                }
            }
        }
        // …/ClipSync.app/Contents/PlugIns/ClipSyncShare.appex → …/ClipSync.app
        let app = Bundle.main.bundleURL
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .deletingLastPathComponent()
        if !urls.isEmpty {
            let config = NSWorkspace.OpenConfiguration()
            config.activates = false
            do {
                _ = try await NSWorkspace.shared.open(urls, withApplicationAt: app, configuration: config)
            } catch {
                NSLog("ClipSync share: handing files to the app failed: \(error)")
            }
        }
        extensionContext?.completeRequest(returningItems: nil, completionHandler: nil)
    }

    /// The file or folder an attachment stands for. Finder offers files as
    /// public.file-url; a folder may come only as public.folder/directory.
    private static func fileURL(from provider: NSItemProvider) async -> URL? {
        for type in [UTType.fileURL, .folder, .directory] where provider.hasItemConformingToTypeIdentifier(type.identifier) {
            if let url = await load(provider, type: type), url.isFileURL {
                return url
            }
        }
        return nil
    }

    private static func load(_ provider: NSItemProvider, type: UTType) async -> URL? {
        await withCheckedContinuation { cont in
            provider.loadItem(forTypeIdentifier: type.identifier, options: nil) { item, _ in
                if let url = item as? URL {
                    cont.resume(returning: url)
                } else if let data = item as? Data {
                    cont.resume(returning: URL(dataRepresentation: data, relativeTo: nil))
                } else {
                    cont.resume(returning: nil)
                }
            }
        }
    }
}

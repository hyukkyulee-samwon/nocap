// swiftc -O macos/koasr/{KoASRModel,tests/ModelTests}.swift -o /tmp/nocap-model-tests
// /tmp/nocap-model-tests [target/koasr/model.gguf]
import Foundation

@main
enum ModelTests {
    static func main() throws {
        let fm = FileManager.default
        let directory = fm.temporaryDirectory.appending(component: UUID().uuidString, directoryHint: .isDirectory)
        try fm.createDirectory(at: directory, withIntermediateDirectories: false)
        defer { try? fm.removeItem(at: directory) }
        let file = directory.appending(component: KoASRModel.fileURL.lastPathComponent)
        precondition(KoASRModel.verifiedURL(at: file) == nil)
        precondition(KoASRModel.verifiedURL(at: directory) == nil)

        try Data("truncated".utf8).write(to: file)
        precondition(KoASRModel.verifiedURL(at: file) == nil)

        // Sparse file with a correct length but incorrect hash.
        let handle = try FileHandle(forWritingTo: file)
        try handle.truncate(atOffset: 527_797_280)
        try handle.close()
        precondition(KoASRModel.verifiedURL(at: file) == nil)

        if let source = CommandLine.arguments.dropFirst().first {
            let model = URL(filePath: source)
            precondition(KoASRModel.verifiedURL(at: model) == model)
            let alias = directory.appending(component: "alias.gguf")
            try fm.createSymbolicLink(at: alias, withDestinationURL: model.absoluteURL)
            precondition(KoASRModel.verifiedURL(at: alias) == nil)
        }
        print("Model verification tests passed.")
    }
}

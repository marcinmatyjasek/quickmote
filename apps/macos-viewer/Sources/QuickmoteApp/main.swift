import AppKit
import Foundation
import QuickmoteAppCore

private func writeStderr(_ message: String) {
    FileHandle.standardError.write(Data((message + "\n").utf8))
}

let arguments = Array(CommandLine.arguments.dropFirst())

let options: AppCliOptions
do {
    options = try AppCliOptions.parse(arguments)
} catch {
    writeStderr("Error: \(error.localizedDescription)")
    writeStderr("")
    writeStderr(AppCliOptions.usageText)
    exit(2)
}

if options.showHelp {
    print(AppCliOptions.usageText)
    exit(0)
}

if options.selfTest {
    let result = AppSelfTest.run()
    if result.passed {
        print(result.marker)
        exit(0)
    } else {
        writeStderr("\(result.marker): \(result.error ?? "unknown error")")
        exit(1)
    }
}

MainActor.assumeIsolated {
    let app = NSApplication.shared
    let delegate = QuickmoteAppDelegate(initialLanguage: options.language)
    app.delegate = delegate
    withExtendedLifetime(delegate) {
        app.run()
    }
}

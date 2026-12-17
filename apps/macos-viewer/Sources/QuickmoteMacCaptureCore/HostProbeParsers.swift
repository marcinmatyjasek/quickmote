import Foundation

/// Pure parsers for non-destructive macOS host diagnostics used by `--probe-json`.
public enum HostProbeParsers {
    /// Parses `fdesetup status` stdout into `true` ("FileVault is On"), `false` ("FileVault is Off"), or `nil`.
    public static func parseFileVaultStatus(_ output: String) -> Bool? {
        let lower = output.lowercased()
        if lower.contains("filevault is on") {
            return true
        }
        if lower.contains("filevault is off") {
            return false
        }
        return nil
    }

    /// Parses `pmset -g` stdout for the `womp` (Wake on Network Access) setting.
    public static func parseWakeOnNetwork(_ output: String) -> Bool? {
        for rawLine in output.split(whereSeparator: \.isNewline) {
            let parts = rawLine.split(whereSeparator: \.isWhitespace)
            if parts.count >= 2, parts[0] == "womp" {
                if parts[1] == "1" {
                    return true
                }
                if parts[1] == "0" {
                    return false
                }
            }
        }
        return nil
    }

    /// Computes the median (p50) of a non-empty array of millisecond samples.
    public static func medianMs(_ samples: [Double]) -> Double? {
        guard !samples.isEmpty else { return nil }
        let sorted = samples.sorted()
        let mid = sorted.count / 2
        if sorted.count % 2 == 1 {
            return sorted[mid]
        }
        return (sorted[mid - 1] + sorted[mid]) / 2.0
    }
}

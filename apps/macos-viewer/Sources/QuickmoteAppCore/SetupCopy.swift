import Foundation

extension AppLanguage {
    public static func preferred(_ locale: String) -> Self {
        locale.lowercased().prefix(2) == "pl" ? .pl : .en
    }
}

public enum WaitingState {
    case connecting, ready, retry(UInt64)

    public func label(_ copy: SetupCopy) -> String {
        switch self {
        case .connecting: return copy.connecting
        case .ready: return copy.negotiated(input: true)
        case .retry(let seconds): return copy.reconnecting + " " + String(seconds) + " s"
        }
    }
}

public struct SetupCopy {
    public var gestures: String { polish ? "Przechwytuj gesty gładzika w sesjach" : "Capture trackpad gestures in sessions" }
    public var renew: String { polish ? "Kod jest już nieaktywny. Wygeneruj nowy kod i porównaj go na obu ekranach." : "This code is inactive. Generate a new code and compare it on both screens." }
    private let polish: Bool
    public init(_ language: AppLanguage) { polish = language == .pl }

    public func networkHelp(_ status: String) -> String {
        switch status {
        case "not_installed": return networkInstall
        case "needs_approval": return polish ? "Oczekiwanie na zgodę administratora" : "Waiting for administrator approval"
        case "needs_login": return networkLogin
        default: return networkStart
        }
    }

    public var testInput: String { polish ? "Wpisz tekst, aby sprawdzić sterowanie" : "Type here to test remote control" }
    public var backgroundHelp: String {
        polish ? "Zamknięcie okna pozostawia dostęp przez menu. Automatyczny start włączysz w ustawieniach." :
            "Closing the window keeps sharing available from the menu bar. Enable automatic startup in Settings."
    }

    public func negotiated(input: Bool) -> String {
        if input { return polish ? "Pulpit gotowy" : "Desktop ready" }
        return polish ? "Tylko podgląd. Sprawdź uprawnienia sterowania na udostępnianym komputerze." :
            "View only. Check remote control permissions on the sharing computer."
    }

    public var approve: String { polish ? "Kody są zgodne. Aktywuj kod" : "Codes match. Activate code" }
    public var share: String { polish ? "Udostępnij ten komputer" : "Share this computer" }
    public var join: String { polish ? "Połącz z innym komputerem" : "Connect to another computer" }
    public var welcome: String { polish ? "Co chcesz zrobić?" : "What would you like to do?" }
    public var intro: String { polish ? "Połącz oba komputery z tą samą siecią Tailscale. Quickmote nie wymaga konta." : "Use the same Tailscale network on both computers. Quickmote needs no account." }
    public var networkInstall: String { polish ? "Zainstaluj Tailscale" : "Install Tailscale" }
    public var networkLogin: String { polish ? "Zaloguj się do Tailscale" : "Sign in to Tailscale" }
    public var networkStart: String { polish ? "Połącz z Tailscale" : "Connect to Tailscale" }
    public var retry: String { polish ? "Sprawdź ponownie" : "Check again" }
    public var choose: String { polish ? "Wybierz komputer lub wklej link parowania" : "Select a computer or paste a pairing link" }
    public var details: String { polish ? "Zaawansowane" : "Advanced" }
    public var pairNow: String { polish ? "Sparuj i połącz" : "Pair and connect" }
    public var invite: String { polish ? "Zezwól na dostęp i pokaż kod" : "Allow access and show code" }
    public var consent: String { polish ? "Udostępnienie włączy połączenia przychodzące. Osoba z kodem w Twojej sieci może widzieć ekran, sterować komputerem i synchronizować tekst. Udostępnij kod tylko zaufanemu urządzeniu." : "Sharing enables incoming connections. Anyone with this code on your network can view and control this computer and sync text. Only share it with a device you trust." }
    public var paste: String { polish ? "Wpisz kod lub wklej link parowania" : "Enter code or paste pairing link" }
    public var pasteLink: String { polish ? "Wklej link parowania" : "Paste pairing link" }
    public var copyLink: String { polish ? "Kopiuj link do parowania" : "Copy pairing link" }
    public var pairHelp: String { polish ? "Otwórz Kod parowania na drugim komputerze. Wybierz jego nazwę i wpisz kod lub wklej link. Jeśli brakuje komputera, wpisz jego adres w opcjach zaawansowanych." : "Open Pairing code on the other computer. Select its name and enter its code, or paste its link. For a missing computer, enter its address in Advanced." }
    public var loginFailed: String {
        polish ? "Nie udało się zmienić autostartu. Otwórz Ustawienia systemowe i sprawdź opcje logowania." :
            "Could not change startup settings. Check Login Items in System Settings and try again."
    }
    public var login: String { polish ? "Udostępniaj po zalogowaniu" : "Start sharing at login" }
    public var background: String { polish ? "Pozostaw Quickmote w tle" : "Keep Quickmote running in the background" }
    public var endShare: String { polish ? "Zamknięcie okna wyłączy zdalny dostęp." : "Closing this window will stop remote access." }
    public var quitShare: String { polish ? "Wyłącz dostęp i zakończ" : "Stop sharing and quit" }
    public var networkOnly: String { polish ? "W sieci" : "On network" }
    public var connecting: String { polish ? "Łączenie…" : "Connecting…" }
    public var reconnecting: String { polish ? "Wznawianie…" : "Reconnecting…" }
    public var hostHelp: String { polish ? "Brak odpowiedzi. Sprawdź Tailscale i zdalny dostęp na drugim komputerze." : "No response. Check Tailscale and incoming access on the other computer." }
    public var check: String { polish ? "Wpisz tekst w tym polu ze zdalnego okna i rozłącz się. Połącz się z listy zapisanych urządzeń. Gość w trybie przenośnym potrzebuje nowego kodu." : "Type in this field from the remote window, then disconnect. Reconnect from saved devices. Portable guests need a new code." }
    public var failed: String { polish ? "Sprawdź kod lub wygeneruj nowy na drugim komputerze." : "Check the code or ask for a new one on the other computer." }
    public var ready: String { polish ? "Gotowy do parowania" : "Ready to pair" }
    public var pairDone: String { polish ? "Sparowano. Zarządzaj dostępem w menu urządzenia." : "Paired. Manage access in the device menu." }
    public var startHelp: String { polish ? "Po zalogowaniu zaufane urządzenia mogą się łączyć, gdy działa Quickmote. Wyłącz tę opcję, aby zatrzymać automatyczne udostępnianie." : "After sign-in, trusted devices can connect while Quickmote runs. Turn off this option to stop automatic sharing." }
    public var confirm: String { polish ? "Porównaj nazwę i kod na obu ekranach. Aktywuj kod na udostępnianym komputerze przed parowaniem." : "Compare the name and code on both screens. Activate the code on the sharing computer before pairing." }
}

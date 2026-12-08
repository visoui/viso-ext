// The `viso::scanner` example its docs show, verbatim.
export component Scan {
    state found = "Point the camera at a code"
    state scanning = true

    view {
        Column {
            CodeScanner {
                formats: ["qr", "ean_13"]
                playing: scanning
                width: 320dp
                height: 320dp
                on scanned(code) {
                    found = "{code.format}: {code.text}"
                    scanning = false
                }
            }
            Text(found)
            Button("Scan again") {
                on click { scanning = true }
            }
        }
    }
}

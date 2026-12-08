// A pure `.vs` scanner: the camera in a box, each code it reads told.
import viso::scanner::Code

export component Scan {
    state found = "nothing yet"
    state count = 0

    view {
        Column {
            CodeScanner {
                formats: ["qr"]
                width: 300dp
                height: 300dp
                on scanned(code) {
                    count += 1
                    found = "#{count} {code.format} {code.text} {code.corners.len()}"
                }
            }
            Text(found) { width: 300dp; height: 20dp }
        }
    }
}

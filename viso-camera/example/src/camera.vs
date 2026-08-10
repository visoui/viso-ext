export component Camera {
    state playing = true;
    state back = false;
    state shown = false;

    view {
        Column {
            width: 100%;
            gap: 8dp;
            CameraView {
                facing: if back { CameraFacing::back } else { CameraFacing::front };
                width: 100%;
                height: 480dp;
                bind playing <=> playing;
                on loaded(size) { shown = true; }
                semantics.label: "The camera's picture";
            }
            Row {
                gap: 8dp;
                Button(if playing { "Pause" } else { "Play" }) {
                    width: 120dp;
                    height: 32dp;
                    on click { playing = !playing; }
                }
                Button(if back { "Front camera" } else { "Back camera" }) {
                    width: 160dp;
                    height: 32dp;
                    on click { back = !back; }
                }
                Text(if shown { "Capturing" } else { "Opening the camera" })
            }
        }
    }
}

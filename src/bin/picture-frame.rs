//! Linux desktop entry point: runs the REAL PictureFrame UI via the shared
//! frame loop in the `frame_viewer` library (src/linux_main.rs).

#![cfg(feature = "linux")]

fn main() {
    frame_viewer::run_linux();
}
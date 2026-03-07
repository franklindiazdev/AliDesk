// Where the program looks for the FFmpeg it is linked with: the one of this folder is in no place the
// system looks in
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=FFMPEG_DIR");
    // Without the feature, nothing of FFmpeg is linked
    if std::env::var_os("CARGO_FEATURE_H264").is_none() {
        return;
    }
    // Without the variable, the FFmpeg of the system, which is found on its own
    let Some(ffmpeg) = std::env::var_os("FFMPEG_DIR") else { return };
    let libraries = PathBuf::from(ffmpeg).join("lib");
    // One removed, or built again, is looked at again
    println!("cargo:rerun-if-changed={}", libraries.display());
    // Stopped here rather than linked with the system's in its place
    assert!(libraries.is_dir(), "build/ffmpeg is not there: run scripts/build_ffmpeg.sh");
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", libraries.display());
}

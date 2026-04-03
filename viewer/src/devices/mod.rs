// What the page has of the browser, for the desktop

// The windows of the desktop, as its session sends them: one, with its whole screen
// (with web/remote_display.js)
pub mod remote_display;
// What its apps play, and the microphone for them (with web/remote_sound.js). Only the browser has any
pub mod remote_sound;
// And the camera for them (with web/remote_camera.js)
pub mod remote_camera;

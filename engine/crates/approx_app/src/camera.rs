use approx_core::Transform;
use glam::{Quat, Vec3};
use winit::keyboard::KeyCode;
use std::collections::HashSet;

/// Raw keyboard & mouse input state shared between the window thread and simulation thread.
#[derive(Debug, Default, Clone)]
pub struct LiveInput {
    pub pressed_keys: HashSet<KeyCode>,
    pub rmb_held: bool,
    pub lmb_held: bool,
    pub mouse_delta: [f32; 2],
    pub scroll_delta: f32,
}

impl LiveInput {
    pub fn key(&self, code: KeyCode) -> bool {
        self.pressed_keys.contains(&code)
    }

    pub fn take_mouse_delta(&mut self) -> [f32; 2] {
        let d = self.mouse_delta;
        self.mouse_delta = [0.0, 0.0];
        d
    }

    pub fn take_scroll_delta(&mut self) -> f32 {
        let s = self.scroll_delta;
        self.scroll_delta = 0.0;
        s
    }
}

/// Interactive fly camera controller (WASD + Q/E + Space/Ctrl + Right-Mouse drag to look).
#[derive(Debug, Clone, Copy)]
pub struct FlyCameraController {
    pub yaw: f32,
    pub pitch: f32,
    pub speed: f32,
    pub sensitivity: f32,
}

impl Default for FlyCameraController {
    fn default() -> Self {
        Self {
            yaw: 0.0,
            pitch: -0.25,
            speed: 8.0,
            sensitivity: 0.0045,
        }
    }
}

impl FlyCameraController {
    pub fn from_transform(tf: &Transform) -> Self {
        let fwd = (tf.rotation * Vec3::NEG_Z).normalize_or_zero();
        let yaw = (-fwd.x).atan2(-fwd.z);
        let pitch = fwd.y.clamp(-0.99, 0.99).asin();
        Self {
            yaw,
            pitch,
            ..Default::default()
        }
    }

    pub fn update(&mut self, tf: &mut Transform, input: &mut LiveInput, dt: f32) {
        let delta = input.take_mouse_delta();
        let scroll = input.take_scroll_delta();
        if scroll.abs() > 0.0 {
            self.speed = (self.speed * (1.0 + scroll * 0.15)).clamp(1.0, 60.0);
        }

        if input.rmb_held {
            self.yaw -= delta[0] * self.sensitivity;
            self.pitch = (self.pitch - delta[1] * self.sensitivity).clamp(-1.52, 1.52);
        }

        let rot = Quat::from_euler(glam::EulerRot::YXZ, self.yaw, self.pitch, 0.0);
        tf.rotation = rot;

        let forward = rot * Vec3::NEG_Z;
        let right = rot * Vec3::X;
        let mut dir = Vec3::ZERO;

        if input.key(KeyCode::KeyW) {
            dir += forward;
        }
        if input.key(KeyCode::KeyS) {
            dir -= forward;
        }
        if input.key(KeyCode::KeyD) {
            dir += right;
        }
        if input.key(KeyCode::KeyA) {
            dir -= right;
        }
        if input.key(KeyCode::Space) || input.key(KeyCode::KeyE) {
            dir += Vec3::Y;
        }
        if input.key(KeyCode::ControlLeft) || input.key(KeyCode::KeyQ) {
            dir -= Vec3::Y;
        }

        if dir.length_squared() > 1e-6 {
            let mult = if input.key(KeyCode::ShiftLeft) { 2.5 } else { 1.0 };
            tf.position += dir.normalize() * self.speed * mult * dt;
        }
    }
}

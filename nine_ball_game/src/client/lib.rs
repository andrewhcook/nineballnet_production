use bevy::core_pipeline::bloom::BloomSettings;
use bevy::core_pipeline::tonemapping::Tonemapping;
use bevy::prelude::*;
use bevy::render::render_asset::RenderAssetUsages;
use bevy::render::render_resource::{Extent3d, PrimitiveTopology, TextureDimension, TextureFormat};
use bevy::ui::RelativeCursorPosition;
use bevy::window::PrimaryWindow;
use bevy_rapier3d::prelude::*;
use ewebsock::{WsEvent, WsMessage, WsReceiver, WsSender};
use meshtext::{MeshGenerator, MeshText, TextSection as _};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use wasm_bindgen::prelude::*;


use crate::{
    ClientMessage, GamePhase, GameState, WhoseMove, CUE_BALL_RADIUS, STANDARD_BALL_RADIUS,
    TABLE_LENGTH, TABLE_WIDTH, TARGET_BALL_TORUS_DIMENSIONS,
};

#[path = "tactics.rs"]
pub mod tactics;
pub use tactics::{load_tactic_json, reset_tactic, run_tactics_engine};

pub (super) const FONT_BYTES: &[u8] = include_bytes!("../../assets/fonts/Roboto-Black.ttf");
const CAMERA_HEIGHT: Vec3 = Vec3 {
    x: 0.0,
    y: 1.97,
    z: 0.0,
};

const SPIN_BALL_PX: f32 = 104.0;
const SPIN_BORDER_PX: f32 = 2.0;
const SPIN_INNER_PX: f32 = SPIN_BALL_PX - SPIN_BORDER_PX * 2.0;
const SPIN_DOT_PX: f32 = 14.0;
const MAX_SPIN_RADIUS: f32 = 0.78;

const SHOT_POWER_MIN: f32 = 1.0;
const SHOT_POWER_MAX: f32 = 4.5;
const POWER_BAR_HEIGHT_PX: f32 = 14.0;

#[derive(Component)]
pub(super) struct PowerMeterFill;
#[derive(Component)]
pub(super) struct PowerMeterValueText;

// --- JS Interop Bridge (Notifies lobby_browse.html / matchmaking.html) ---
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = window, js_name = onGameFinished, catch)]
    fn js_on_game_finished(title: &str, subtitle: &str) -> Result<(), JsValue>;
}

// --- Thread-Safe Network Client (for WASM target) ---
#[derive(Resource)]
struct NetworkClient {
    sender: WsSender,
    receiver: WsReceiver,
}

// UNSAFE: WsReceiver uses std::sync::mpsc::Receiver, which is not Send+Sync in Bevy's context.
// Since the client targets single-threaded WASM, this is safe on the main thread.
unsafe impl Send for NetworkClient {}
unsafe impl Sync for NetworkClient {}

#[derive(Resource)]
struct ConnectionTicket {
    gateway_url: String,
    handoff_token: String,
}

#[derive(Resource, Default)]
struct NetworkLifecycle {
    opened: bool,
    closed_unexpectedly: bool,
    last_error: Option<String>,
}



// --- Single-Window Cue-Ball Spin Selection ---
#[derive(Resource, Default)]
pub (super) struct SpinSelection {
    /// Normalized cue-tip offset: x = right(+)/left(-) English, y = follow(+)/draw(-)
    pub (super) offset: Vec2,
    pub (super) dragging: bool,
    pub (super) pointer_captured: bool,
}

impl SpinSelection {
   pub (super) fn reset(&mut self) {
        self.offset = Vec2::ZERO;
        self.dragging = false;
    }

    fn label(&self) -> String {
        if self.offset.length() < 0.08 {
            return "Center".into();
        }
        let vert = if self.offset.y > 0.18 {
            Some("Follow")
        } else if self.offset.y < -0.18 {
            Some("Draw")
        } else {
            None
        };
        let horiz = if self.offset.x > 0.18 {
            Some("Right")
        } else if self.offset.x < -0.18 {
            Some("Left")
        } else {
            None
        };
        match (vert, horiz) {
            (Some(v), Some(h)) => format!("{v} • {h}"),
            (Some(v), None) => v.into(),
            (None, Some(h)) => format!("{h} English"),
            (None, None) => "Center".into(),
        }
    }
}

// --- Ephemeral Expository Banner State ---
#[derive(Resource)]
struct ExpositoryTracker {
    initialized: bool,
    match_ended: bool,
    end_exit_timer: Option<f32>,
    prev_phase: GamePhase,
    prev_whose_move: WhoseMove,
    prev_object_balls: HashSet<u32>,
    prev_cue_present: bool,
    cue_scratched_this_shot: bool,
    announced_match_ball: bool,
    headline: String,
    subtitle: String,
    accent: Color,
    elapsed: f32,
    hold_duration: f32,
}

impl Default for ExpositoryTracker {
    fn default() -> Self {
        Self {
            initialized: false,
            match_ended: false,
            end_exit_timer: None,
            prev_phase: GamePhase::PreShot,
            prev_whose_move: WhoseMove::Player1,
            prev_object_balls: HashSet::new(),
            prev_cue_present: true,
            cue_scratched_this_shot: false,
            announced_match_ball: false,
            headline: "CONNECTING TO TABLE".into(),
            subtitle: "Waiting for match server...".into(),
            accent: Color::srgb(0.45, 0.78, 1.0),
            elapsed: 0.0,
            hold_duration: 6.0,
        }
    }
}

impl ExpositoryTracker {
    fn push(
        &mut self,
        headline: impl Into<String>,
        subtitle: impl Into<String>,
        accent: Color,
        hold: f32,
    ) {
        self.headline = headline.into();
        self.subtitle = subtitle.into();
        self.accent = accent;
        self.elapsed = 0.0;
        self.hold_duration = hold;
    }

    fn alpha(&self) -> f32 {
        let fade_in = 0.22;
        let fade_out = 0.75;
        if self.elapsed < fade_in {
            (self.elapsed / fade_in).clamp(0.0, 1.0)
        } else if self.elapsed < fade_in + self.hold_duration {
            1.0
        } else {
            let t = (self.elapsed - fade_in - self.hold_duration) / fade_out;
            (1.0 - t).clamp(0.0, 1.0)
        }
    }
}

// --- UI Marker Components ---
#[derive(Component)]
struct EphemeralBannerRoot;
#[derive(Component)]
struct EphemeralHeadlineText;
#[derive(Component)]
struct EphemeralSubtitleText;
#[derive(Component)]
struct PersistentStatusText;
#[derive(Component)]
pub (super) struct SpinPanelRoot;
#[derive(Component)]
pub (super) struct SpinBallPad;
#[derive(Component)]
pub (super) struct SpinTipDot;
#[derive(Component)]
pub (super) struct SpinLabelText;

// --- Shared Protocols (Retained for Compatibility) ---
#[allow(dead_code)]
#[derive(Serialize, Deserialize, Debug)]
pub struct ShotInfo {
    pub shot_power: f32,
    pub linvel: Vec3,
    pub angvel: Vec3,
}

#[allow(dead_code, non_camel_case_types)]
#[derive(Serialize, Deserialize, Debug)]
pub enum TypeOfMessage {
    shot_info(ShotInfo),
    ball_in_hand_placement(Vec3),
}

// --- Gameplay / Visual Components ---
#[derive(Component)]
struct MyGameCamera;
#[derive(Component)]
pub (super) struct CueBall;
#[derive(Component, Debug, Copy, Clone, Eq, PartialEq, Hash)]
pub (super) struct PoolBalls(u32);
#[derive(Component)]
pub (super) struct ShotPower(f32, bool);
#[derive(Component)]
struct Aimer;
#[derive(Component)]
struct ContactAngleVisual;
#[derive(Component)]
struct BallReactionVector;
#[derive(Component)]
struct FloatingNumber(usize);
#[derive(Component)]
pub (super) struct TargetBallTorus;

#[derive(States, Debug, Clone, PartialEq, Eq, Hash)]
struct CorrectObjectBall(PoolBalls);

#[wasm_bindgen]
pub fn run_game(canvas_id: String, gateway_url: String, handoff_token: String) {
    let mut app = App::new();

    app.add_plugins(DefaultPlugins.set(WindowPlugin {
        primary_window: Some(Window {
            canvas: Some(format!("#{}", canvas_id)),
            fit_canvas_to_parent: true,
            ..default()
        }),
        ..default()
    }));

    app.insert_resource(ConnectionTicket {
        gateway_url,
        handoff_token,
    });

    configure_app(&mut app);
    app.add_systems(Startup, connect_to_server_system);
    app.run();
}

fn connect_to_server_system(mut commands: Commands, ticket: Res<ConnectionTicket>) {
    connect_to_server(&mut commands, &ticket.gateway_url, &ticket.handoff_token);
}

fn configure_app(app: &mut App) {
    app.add_plugins(RapierPhysicsPlugin::<NoUserData>::default())
        .add_plugins(RapierDebugRenderPlugin::default())
        .insert_resource(GameState::default())
        .insert_resource(NetworkLifecycle::default())
        .insert_resource(ExpositoryTracker::default())
        .insert_resource(SpinSelection::default())
        .add_systems(Startup, (setup, spawn_pool_balls, setup_physics, setup_hud))
        .add_systems(
            Startup,
            setup_numbers_above_pool_balls.after(spawn_pool_balls),
        )
        .add_systems(
            Update,
            (
                handle_network,
                update_expository_hud.after(handle_network),
                render_gamestate.after(update_expository_hud),
            ),
        )
        .add_systems(
            Update,
            (
                update_spin_widget,
                aim_system.after(update_spin_widget),
                rotate_torus,
             query_target_ball_torus_in_nine_ball,
             set_correct_object_ball_after_shot_in_nine_ball,
             display_shot_power.after(update_spin_widget),
             increase_shot_power,
             update_power_meter.after(increase_shot_power),
             ball_in_hand.after(update_spin_widget),
            )
            .run_if(should_show_player_shot_controls),
        )
        .add_systems(
            Update,
            despawn_aimer_polyline.run_if(should_not_show_player_shot_controls),
        );

    app.insert_resource(AmbientLight {
        color: Color::srgb(0.95, 0.96, 1.0),
        brightness: 260.0,
    });
    app.insert_state(CorrectObjectBall(PoolBalls(1)));
}

// --- Procedural Textures for Realistic Felt & Mahogany Rails ---

fn hash2d(x: u32, y: u32) -> f32 {
    let mut n = x
        .wrapping_mul(374_761_393)
        .wrapping_add(y.wrapping_mul(668_265_263));
    n = (n ^ (n >> 13)).wrapping_mul(1_274_126_177);
    let bits = n ^ (n >> 16);
    (bits & 0xFFFF) as f32 / 65535.0
}

fn value_noise(x: f32, y: f32) -> f32 {
    let ix = x.floor() as i32;
    let iy = y.floor() as i32;
    let fx = x - x.floor();
    let fy = y - y.floor();
    let u = fx * fx * (3.0 - 2.0 * fx);
    let v = fy * fy * (3.0 - 2.0 * fy);

    let a = hash2d(ix as u32, iy as u32);
    let b = hash2d((ix + 1) as u32, iy as u32);
    let c = hash2d(ix as u32, (iy + 1) as u32);
    let d = hash2d((ix + 1) as u32, (iy + 1) as u32);

    let ab = a + (b - a) * u;
    let cd = c + (d - c) * u;
    ab + (cd - ab) * v
}

/// Generates a 256x512 tournament worsted-wool felt texture (Simonis blue) with twill weave and subtle edge shading.
fn create_felt_texture(images: &mut Assets<Image>) -> Handle<Image> {
    let w: u32 = 256;
    let h: u32 = 512;
    let mut data = Vec::with_capacity((w * h * 4) as usize);

    for y in 0..h {
        let ny = (y as f32 / h as f32) * 2.0 - 1.0;
        for x in 0..w {
            let nx = (x as f32 / w as f32) * 2.0 - 1.0;

            let edge_x = (1.0 - nx.abs()).clamp(0.0, 1.0);
            let edge_y = (1.0 - ny.abs()).clamp(0.0, 1.0);
            let rail_shadow = 0.80 + 0.20 * (edge_x.min(edge_y) * 5.0).clamp(0.0, 1.0);

            let center_glow = 1.05 - 0.14 * (nx * nx * 0.6 + ny * ny * 0.45);
            let twill = if (x + y) % 3 == 0 { 0.018 } else { -0.009 };
            let grain = (hash2d(x, y) - 0.5) * 0.055;
            let nap = (value_noise(x as f32 * 0.09, y as f32 * 0.09) - 0.5) * 0.04;

            let shade = (rail_shadow * center_glow + twill + grain + nap).clamp(0.55, 1.18);

            let r = (22.0 * shade).clamp(0.0, 255.0) as u8;
            let g = (114.0 * shade).clamp(0.0, 255.0) as u8;
            let b = (182.0 * shade).clamp(0.0, 255.0) as u8;

            data.extend_from_slice(&[r, g, b, 255]);
        }
    }

    let image = Image::new(
        Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::RENDER_WORLD,
    );
    images.add(image)
}

/// Generates a 256x256 warm satin-lacquered mahogany/walnut wood-grain texture for the table rails.
fn create_wood_texture(images: &mut Assets<Image>) -> Handle<Image> {
    let w: u32 = 256;
    let h: u32 = 256;
    let mut data = Vec::with_capacity((w * h * 4) as usize);

    for y in 0..h {
        for x in 0..w {
            let fx = x as f32 * 0.055;
            let fy = y as f32 * 0.012;
            let warp =
                value_noise(fx * 1.4, fy * 2.5) * 3.8 + value_noise(fx * 3.5, fy * 5.0) * 1.1;
            let rings = ((fx * 2.4 + warp).sin() * 0.5 + 0.5).powf(1.4);
            let pores = (hash2d(x, y) - 0.5) * 0.06;

            let t = (rings + pores).clamp(0.0, 1.0);
            let r = (54.0 + t * 56.0).clamp(0.0, 255.0) as u8;
            let g = (24.0 + t * 26.0).clamp(0.0, 255.0) as u8;
            let b = (12.0 + t * 12.0).clamp(0.0, 255.0) as u8;

            data.extend_from_slice(&[r, g, b, 255]);
        }
    }

    let image = Image::new(
        Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::RENDER_WORLD,
    );
    images.add(image)
}

/// Builds a centered, flat 3D mesh from `meshtext` for the "nine-ball.net" felt logo.
fn build_centered_text_mesh(text: &str, target_width: f32) -> Mesh {
    let mut generator = MeshGenerator::new(FONT_BYTES);
    let raw: MeshText = generator
        .generate_section(text, false, None)
        .expect("Failed to generate felt logo mesh");

    let mut positions: Vec<[f32; 3]> = raw
        .vertices
        .chunks(3)
        .map(|c| [c[0], c[1], c[2]])
        .collect();

    let (mut min_x, mut max_x) = (f32::MAX, f32::MIN);
    let (mut min_y, mut max_y) = (f32::MAX, f32::MIN);
    for p in &positions {
        min_x = min_x.min(p[0]);
        max_x = max_x.max(p[0]);
        min_y = min_y.min(p[1]);
        max_y = max_y.max(p[1]);
    }

    let width = (max_x - min_x).max(1e-4);
    let cx = (min_x + max_x) * 0.5;
    let cy = (min_y + max_y) * 0.5;
    let scale = target_width / width;

    for p in &mut positions {
        p[0] = (p[0] - cx) * scale;
        p[1] = (p[1] - cy) * scale;
        p[2] = 0.0;
    }

    let uvs = vec![[0.0_f32, 0.0_f32]; positions.len()];
    let normals = vec![[0.0_f32, 0.0_f32, 1.0_f32]; positions.len()];
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    mesh
}

// --- Table & Visual Setup ---

pub (super) fn setup_physics(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut images: ResMut<Assets<Image>>,
) {
    let felt_tex = create_felt_texture(&mut images);
    let wood_tex = create_wood_texture(&mut images);

    let felt_material = materials.add(StandardMaterial {
        base_color: Color::WHITE,
        base_color_texture: Some(felt_tex),
        perceptual_roughness: 0.92,
        reflectance: 0.08,
        metallic: 0.0,
        ..default()
    });

    let cushion_cloth_material = materials.add(StandardMaterial {
        base_color: Color::srgb(0.06, 0.34, 0.56),
        perceptual_roughness: 0.88,
        reflectance: 0.12,
        metallic: 0.0,
        ..default()
    });

    let wood_rail_material = materials.add(StandardMaterial {
        base_color: Color::WHITE,
        base_color_texture: Some(wood_tex),
        perceptual_roughness: 0.24,
        reflectance: 0.60,
        metallic: 0.05,
        ..default()
    });

    let casting_material = materials.add(StandardMaterial {
        base_color: Color::srgb(0.18, 0.19, 0.21),
        perceptual_roughness: 0.35,
        metallic: 0.85,
        reflectance: 0.6,
        ..default()
    });

    let pocket_hole_material = materials.add(StandardMaterial {
        base_color: Color::srgb(0.02, 0.02, 0.025),
        perceptual_roughness: 1.0,
        reflectance: 0.0,
        unlit: true,
        ..default()
    });

    let diamond_material = materials.add(StandardMaterial {
        base_color: Color::srgb(0.95, 0.91, 0.82),
        perceptual_roughness: 0.2,
        reflectance: 0.5,
        ..default()
    });

    let marking_material = materials.add(StandardMaterial {
        base_color: Color::srgba(0.88, 0.95, 1.0, 0.28),
        alpha_mode: AlphaMode::Blend,
        perceptual_roughness: 0.95,
        reflectance: 0.05,
        depth_bias: 4.0,
        ..default()
    });

    let room_floor_material = materials.add(StandardMaterial {
        base_color: Color::srgb(0.06, 0.07, 0.085),
        perceptual_roughness: 0.95,
        reflectance: 0.05,
        ..default()
    });

    let torus_material = materials.add(StandardMaterial {
        base_color: Color::srgb(1.0, 0.84, 0.22),
        emissive: LinearRgba::new(0.85, 0.62, 0.08, 1.0),
        perceptual_roughness: 0.25,
        metallic: 0.4,
        ..default()
    });

    // 1. Dark pool-hall surround floor
    commands.spawn(MaterialMeshBundle {
        mesh: meshes.add(Cuboid::new(10.0, 0.04, 10.0)),
        material: room_floor_material,
        transform: Transform::from_xyz(0.0, -0.06, 0.0),
        ..default()
    });

    // 2. Playing surface (slate bed + woven felt, top face at y = 0.0)
    let bed_w = TABLE_WIDTH * 2.0 + 0.06;
    let bed_l = TABLE_LENGTH * 2.0 + 0.06;
    commands
        .spawn(RigidBody::Fixed)
        .insert(MaterialMeshBundle {
            mesh: meshes.add(Cuboid::new(bed_w, 0.03, bed_l)),
            material: felt_material,
            transform: Transform::from_xyz(0.0, -0.015, 0.0),
            ..default()
        });

    // 3. Centered "nine-ball.net" watermark on the felt
    let cam_tf = Transform::from_translation(CAMERA_HEIGHT).looking_at(Vec3::ZERO, Vec3::Y);
    let logo_mesh = build_centered_text_mesh("nine-ball.net", 0.62);
    let logo_material = materials.add(StandardMaterial {
        base_color: Color::srgba(0.90, 0.96, 1.0, 0.26),
        alpha_mode: AlphaMode::Blend,
        perceptual_roughness: 0.95,
        reflectance: 0.04,
        depth_bias: 6.0,
        ..default()
    });
    commands.spawn(MaterialMeshBundle {
        mesh: meshes.add(logo_mesh),
        material: logo_material,
        transform: Transform {
            translation: Vec3::new(0.0, 0.0008, 0.0),
            rotation: cam_tf.rotation,
            scale: Vec3::ONE,
        },
        ..default()
    });

    // 4. Head string (baulk line) & head/foot spots
    commands.spawn(MaterialMeshBundle {
        mesh: meshes.add(Cuboid::new(TABLE_WIDTH * 1.92, 0.0006, 0.003)),
        material: marking_material.clone(),
        transform: Transform::from_xyz(0.0, 0.0005, -TABLE_WIDTH),
        ..default()
    });
    let spot_mesh = meshes.add(Cylinder::new(0.009, 0.0008));
    for spot_z in [-TABLE_WIDTH, TABLE_WIDTH] {
        commands.spawn(MaterialMeshBundle {
            mesh: spot_mesh.clone(),
            material: marking_material.clone(),
            transform: Transform::from_xyz(0.0, 0.0006, spot_z),
            ..default()
        });
    }

    // 5. Inner cloth-wrapped rubber cushions (matching exact server physics wall coordinates)
    let cushion_h = 0.040;
    let cushion_y = cushion_h * 0.5;
    let side_cushion_mesh = meshes.add(Cuboid::new(0.04, cushion_h, 0.6096 * 2.0));
    let end_cushion_mesh = meshes.add(Cuboid::new(0.6096 * 2.0, cushion_h, 0.04));

    for (sx, sz) in [(1.0, 1.0), (1.0, -1.0), (-1.0, 1.0), (-1.0, -1.0)] {
        commands.spawn(MaterialMeshBundle {
            mesh: side_cushion_mesh.clone(),
            material: cushion_cloth_material.clone(),
            transform: Transform::from_xyz(sx * TABLE_WIDTH, cushion_y, sz * TABLE_WIDTH),
            ..default()
        });
    }
    for sz in [-1.0, 1.0] {
        commands.spawn(MaterialMeshBundle {
            mesh: end_cushion_mesh.clone(),
            material: cushion_cloth_material.clone(),
            transform: Transform::from_xyz(0.0, cushion_y, sz * TABLE_LENGTH),
            ..default()
        });
    }

    // 6. Outer satin-lacquered mahogany hardwood rails
    let rail_w = 0.095;
    let rail_h = 0.048;
    let rail_y = rail_h * 0.5;
    let side_rail_x = TABLE_WIDTH + 0.02 + rail_w * 0.5;
    let end_rail_z = TABLE_LENGTH + 0.02 + rail_w * 0.5;

    let side_wood_mesh = meshes.add(Cuboid::new(rail_w, rail_h, 1.24));
    for (sx, sz) in [(1.0, 1.0), (1.0, -1.0), (-1.0, 1.0), (-1.0, -1.0)] {
        commands.spawn(MaterialMeshBundle {
            mesh: side_wood_mesh.clone(),
            material: wood_rail_material.clone(),
            transform: Transform::from_xyz(sx * side_rail_x, rail_y, sz * TABLE_WIDTH),
            ..default()
        });
    }

    let end_wood_mesh = meshes.add(Cuboid::new(1.24, rail_h, rail_w));
    for sz in [-1.0, 1.0] {
        commands.spawn(MaterialMeshBundle {
            mesh: end_wood_mesh.clone(),
            material: wood_rail_material.clone(),
            transform: Transform::from_xyz(0.0, rail_y, sz * end_rail_z),
            ..default()
        });
    }

    // 7. Recessed black pockets + brushed-metal corner & side pocket castings
    let corner_hole_mesh = meshes.add(Cylinder::new(0.066, 0.006));
    let side_hole_mesh = meshes.add(Cylinder::new(0.062, 0.006));
    let corner_casting_mesh = meshes.add(Cylinder::new(0.118, rail_h + 0.004));
    let side_casting_mesh = meshes.add(Cuboid::new(rail_w + 0.014, rail_h + 0.004, 0.21));

    for (sx, sz) in [(1.0, 1.0), (1.0, -1.0), (-1.0, 1.0), (-1.0, -1.0)] {
        commands.spawn(MaterialMeshBundle {
            mesh: corner_casting_mesh.clone(),
            material: casting_material.clone(),
            transform: Transform::from_xyz(
                sx * (TABLE_WIDTH + 0.032),
                rail_y,
                sz * (TABLE_LENGTH + 0.032),
            ),
            ..default()
        });
        commands.spawn(MaterialMeshBundle {
            mesh: corner_hole_mesh.clone(),
            material: pocket_hole_material.clone(),
            transform: Transform::from_xyz(
                sx * (TABLE_WIDTH - 0.012),
                0.002,
                sz * (TABLE_LENGTH - 0.012),
            ),
            ..default()
        });
    }

    for sx in [-1.0, 1.0] {
        commands.spawn(MaterialMeshBundle {
            mesh: side_casting_mesh.clone(),
            material: casting_material.clone(),
            transform: Transform::from_xyz(sx * side_rail_x, rail_y, 0.0),
            ..default()
        });
        commands.spawn(MaterialMeshBundle {
            mesh: side_hole_mesh.clone(),
            material: pocket_hole_material.clone(),
            transform: Transform::from_xyz(sx * (TABLE_WIDTH + 0.012), 0.002, 0.0),
            ..default()
        });
    }

    // 8. Ivory diamond sights inlaid into the mahogany rails
    let diamond_mesh = meshes.add(Cuboid::new(0.013, 0.002, 0.013));
    let diamond_rot = Quat::from_rotation_y(std::f32::consts::FRAC_PI_4);
    let diamond_y = rail_h + 0.0008;

    for sx in [-1.0, 1.0] {
        for &z_frac in &[0.25_f32, 0.50, 0.75] {
            for sz in [-1.0, 1.0] {
                commands.spawn(MaterialMeshBundle {
                    mesh: diamond_mesh.clone(),
                    material: diamond_material.clone(),
                    transform: Transform {
                        translation: Vec3::new(
                            sx * side_rail_x,
                            diamond_y,
                            sz * TABLE_LENGTH * z_frac,
                        ),
                        rotation: diamond_rot,
                        scale: Vec3::ONE,
                    },
                    ..default()
                });
            }
        }
    }
    for sz in [-1.0, 1.0] {
        for &x_frac in &[-0.5_f32, 0.0, 0.5] {
            commands.spawn(MaterialMeshBundle {
                mesh: diamond_mesh.clone(),
                material: diamond_material.clone(),
                transform: Transform {
                    translation: Vec3::new(TABLE_WIDTH * x_frac, diamond_y, sz * end_rail_z),
                    rotation: diamond_rot,
                    scale: Vec3::ONE,
                },
                ..default()
            });
        }
    }

    // 9. Gameplay helpers (aimer, power oscillator, target torus)
    commands.spawn(ShotPower(SHOT_POWER_MIN, true));
    commands.spawn(Aimer).insert(Sensor);

    commands.spawn(TargetBallTorus).insert(MaterialMeshBundle {
        mesh: meshes.add(TARGET_BALL_TORUS_DIMENSIONS),
        material: torus_material.clone(),
        ..default()
    });
    commands.spawn(TargetBallTorus).insert(MaterialMeshBundle {
        mesh: meshes.add(TARGET_BALL_TORUS_DIMENSIONS),
        material: torus_material,
        ..default()
    });
}

pub (super) fn setup(mut commands: Commands) {
    commands.spawn((
        Camera3dBundle {
            transform: Transform::from_translation(CAMERA_HEIGHT).looking_at(Vec3::ZERO, Vec3::Y),
            tonemapping: Tonemapping::AcesFitted,
            ..Default::default()
        },
        BloomSettings::NATURAL,
        MyGameCamera,
    ));

    // Dual pool-hall overhead shade lights for even illumination + soft ball grounding shadows
    for light_z in [-0.72_f32, 0.72] {
        commands.spawn(PointLightBundle {
            point_light: PointLight {
                intensity: 520_000.0,
                range: 25.0,
                shadows_enabled: true,
                radius: 0.45,
                color: Color::srgb(1.0, 0.96, 0.90),
                ..default()
            },
            transform: Transform::from_xyz(0.0, 4.2, light_z),
            ..default()
        });
    }

    // Subtle rim fill lights to catch rail lacquer and ball specular highlights
    commands.spawn(PointLightBundle {
        point_light: PointLight {
            intensity: 45_000.0,
            range: 20.0,
            shadows_enabled: false,
            color: Color::srgb(0.85, 0.92, 1.0),
            ..default()
        },
        transform: Transform::from_xyz(-3.0, 3.0, 0.0),
        ..default()
    });
    commands.spawn(PointLightBundle {
        point_light: PointLight {
            intensity: 45_000.0,
            range: 20.0,
            shadows_enabled: false,
            color: Color::srgb(1.0, 0.95, 0.88),
            ..default()
        },
        transform: Transform::from_xyz(3.0, 3.0, 0.0),
        ..default()
    });

    commands
        .spawn(ContactAngleVisual)
        .insert(Collider::polyline(
            vec![Vec3::ZERO, Vec3::ZERO],
            Some(vec![[0, 1]]),
        ))
        .insert(Sensor);
    commands
        .spawn(BallReactionVector)
        .insert(Collider::polyline(
            vec![Vec3::ZERO, Vec3::ZERO],
            Some(vec![[0, 1]]),
        ))
        .insert(Sensor);
}

// --- HUD: Ephemeral Banner, Status Pill & Single-Window Spin Widget ---

fn setup_hud(mut commands: Commands, mut fonts: ResMut<Assets<Font>>) {
    let font = fonts.add(Font::try_from_bytes(FONT_BYTES.to_vec()).expect("valid Roboto font"));

    // 1. Top-center ephemeral expository banner
    commands
        .spawn(NodeBundle {
            style: Style {
                position_type: PositionType::Absolute,
                top: Val::Px(18.0),
                left: Val::Px(0.0),
                right: Val::Px(0.0),
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                ..default()
            },
            ..default()
        })
        .with_children(|parent| {
            parent
                .spawn((
                    EphemeralBannerRoot,
                    NodeBundle {
                        style: Style {
                            flex_direction: FlexDirection::Column,
                            align_items: AlignItems::Center,
                            padding: UiRect::axes(Val::Px(22.0), Val::Px(10.0)),
                            border: UiRect::all(Val::Px(1.5)),
                            ..default()
                        },
                        background_color: BackgroundColor(Color::srgba(0.06, 0.09, 0.14, 0.84)),
                        border_color: BorderColor(Color::srgba(0.45, 0.78, 1.0, 0.75)),
                        border_radius: BorderRadius::all(Val::Px(10.0)),
                        ..default()
                    },
                ))
                .with_children(|card| {
                    card.spawn((
                        EphemeralHeadlineText,
                        TextBundle::from_section(
                            "CONNECTING TO TABLE",
                            TextStyle {
                                font: font.clone(),
                                font_size: 22.0,
                                color: Color::srgba(1.0, 1.0, 1.0, 1.0),
                            },
                        )
                        .with_text_justify(JustifyText::Center),
                    ));
                    card.spawn((
                        EphemeralSubtitleText,
                        TextBundle::from_section(
                            "Waiting for match server...",
                            TextStyle {
                                font: font.clone(),
                                font_size: 13.5,
                                color: Color::srgba(0.82, 0.88, 0.96, 0.95),
                            },
                        )
                        .with_text_justify(JustifyText::Center),
                    ));
                });
        });

    // 2. Compact persistent status badge (bottom-left)
    commands
        .spawn(NodeBundle {
            style: Style {
                position_type: PositionType::Absolute,
                bottom: Val::Px(14.0),
                left: Val::Px(16.0),
                padding: UiRect::axes(Val::Px(14.0), Val::Px(7.0)),
                border: UiRect::all(Val::Px(1.0)),
                ..default()
            },
            background_color: BackgroundColor(Color::srgba(0.05, 0.08, 0.12, 0.76)),
            border_color: BorderColor(Color::srgba(0.75, 0.85, 0.98, 0.25)),
            border_radius: BorderRadius::all(Val::Px(8.0)),
            ..default()
        })
        .with_children(|pill| {
            pill.spawn((
                PersistentStatusText,
                TextBundle::from_section(
                    "Connecting...",
                    TextStyle {
                        font: font.clone(),
                        font_size: 13.0,
                        color: Color::srgba(0.92, 0.96, 1.0, 0.92),
                    },
                ),
            ));
        });

        // 3. Right-hand Power Meter + Spin Selector stack
        spawn_right_controls_hud(&mut commands, font);
   
}


/// Spawns the bottom-right HUD stack: oscillating Power Meter directly above the Spin Selector.
pub(super) fn spawn_right_controls_hud(commands: &mut Commands, font: Handle<Font>) {
    let center_dot = (SPIN_INNER_PX - SPIN_DOT_PX) * 0.5;

    commands
        .spawn(NodeBundle {
            style: Style {
                position_type: PositionType::Absolute,
                bottom: Val::Px(14.0),
                right: Val::Px(16.0),
                flex_direction: FlexDirection::Column,
                align_items: AlignItems::Stretch,
                row_gap: Val::Px(10.0),
                ..default()
            },
            ..default()
        })
        .with_children(|col| {
            // 1. Power Meter Card (above the spin selector)
            col.spawn(NodeBundle {
                style: Style {
                    flex_direction: FlexDirection::Column,
                    row_gap: Val::Px(6.0),
                    padding: UiRect::all(Val::Px(10.0)),
                    border: UiRect::all(Val::Px(1.0)),
                    ..default()
                },
                background_color: BackgroundColor(Color::srgba(0.05, 0.08, 0.12, 0.80)),
                border_color: BorderColor(Color::srgba(0.75, 0.85, 0.98, 0.25)),
                border_radius: BorderRadius::all(Val::Px(10.0)),
                ..default()
            })
            .with_children(|card| {
                // Header row: "POWER" on left, live percentage on right
                card.spawn(NodeBundle {
                    style: Style {
                        width: Val::Px(SPIN_BALL_PX),
                        justify_content: JustifyContent::SpaceBetween,
                        align_items: AlignItems::Center,
                        ..default()
                    },
                    ..default()
                })
                .with_children(|row| {
                    row.spawn(TextBundle::from_section(
                        "POWER",
                        TextStyle {
                            font: font.clone(),
                            font_size: 11.0,
                            color: Color::srgba(0.68, 0.78, 0.90, 0.9),
                        },
                    ));
                    row.spawn((
                        PowerMeterValueText,
                        TextBundle::from_section(
                            "0%",
                            TextStyle {
                                font: font.clone(),
                                font_size: 11.5,
                                color: Color::srgba(0.95, 0.97, 1.0, 0.95),
                            },
                        ),
                    ));
                });

                // Recessed horizontal bar track matching the spin ball's width
                card.spawn(NodeBundle {
                    style: Style {
                        width: Val::Px(SPIN_BALL_PX),
                        height: Val::Px(POWER_BAR_HEIGHT_PX),
                        border: UiRect::all(Val::Px(1.0)),
                        overflow: Overflow::clip(),
                        ..default()
                    },
                    background_color: BackgroundColor(Color::srgba(0.02, 0.04, 0.07, 0.92)),
                    border_color: BorderColor(Color::srgba(0.55, 0.65, 0.78, 0.45)),
                    border_radius: BorderRadius::all(Val::Px(5.0)),
                    ..default()
                })
                .with_children(|track| {
                    // Live dynamic fill bar
                    track.spawn((
                        PowerMeterFill,
                        NodeBundle {
                            style: Style {
                                width: Val::Percent(0.0),
                                height: Val::Percent(100.0),
                                ..default()
                            },
                            background_color: BackgroundColor(Color::srgb(0.22, 0.86, 0.48)),
                            ..default()
                        },
                    ));

                    // 25% / 50% / 75% reference ticks drawn above the fill
                    for pct in [25.0_f32, 50.0, 75.0] {
                        track.spawn(NodeBundle {
                            style: Style {
                                position_type: PositionType::Absolute,
                                left: Val::Percent(pct),
                                top: Val::Px(0.0),
                                bottom: Val::Px(0.0),
                                width: Val::Px(1.0),
                                ..default()
                            },
                            background_color: BackgroundColor(Color::srgba(0.04, 0.06, 0.10, 0.55)),
                            ..default()
                        });
                    }
                });
            });

            // 2. Existing Cue-Ball Spin Selector Card (kept separate so hovering the power bar doesn't capture spin clicks)
            col.spawn((
                SpinPanelRoot,
                RelativeCursorPosition::default(),
                NodeBundle {
                    style: Style {
                        flex_direction: FlexDirection::Column,
                        align_items: AlignItems::Center,
                        row_gap: Val::Px(6.0),
                        padding: UiRect::all(Val::Px(10.0)),
                        border: UiRect::all(Val::Px(1.0)),
                        ..default()
                    },
                    background_color: BackgroundColor(Color::srgba(0.05, 0.08, 0.12, 0.80)),
                    border_color: BorderColor(Color::srgba(0.75, 0.85, 0.98, 0.25)),
                    border_radius: BorderRadius::all(Val::Px(10.0)),
                    ..default()
                },
            ))
            .with_children(|panel| {
                panel.spawn(TextBundle::from_section(
                    "SPIN",
                    TextStyle {
                        font: font.clone(),
                        font_size: 11.0,
                        color: Color::srgba(0.68, 0.78, 0.90, 0.9),
                    },
                ));

                panel
                    .spawn((
                        SpinBallPad,
                        RelativeCursorPosition::default(),
                        NodeBundle {
                            style: Style {
                                width: Val::Px(SPIN_BALL_PX),
                                height: Val::Px(SPIN_BALL_PX),
                                border: UiRect::all(Val::Px(SPIN_BORDER_PX)),
                                ..default()
                            },
                            background_color: BackgroundColor(Color::srgb(0.95, 0.94, 0.90)),
                            border_color: BorderColor(Color::srgba(0.55, 0.65, 0.78, 0.65)),
                            border_radius: BorderRadius::all(Val::Percent(50.0)),
                            ..default()
                        },
                    ))
                    .with_children(|ball| {
                        ball.spawn(NodeBundle {
                            style: Style {
                                position_type: PositionType::Absolute,
                                left: Val::Px(0.0),
                                right: Val::Px(0.0),
                                top: Val::Px(SPIN_INNER_PX * 0.5 - 0.5),
                                height: Val::Px(1.0),
                                ..default()
                            },
                            background_color: BackgroundColor(Color::srgba(0.15, 0.20, 0.28, 0.18)),
                            ..default()
                        });
                        ball.spawn(NodeBundle {
                            style: Style {
                                position_type: PositionType::Absolute,
                                top: Val::Px(0.0),
                                bottom: Val::Px(0.0),
                                left: Val::Px(SPIN_INNER_PX * 0.5 - 0.5),
                                width: Val::Px(1.0),
                                ..default()
                            },
                            background_color: BackgroundColor(Color::srgba(0.15, 0.20, 0.28, 0.18)),
                            ..default()
                        });
                        ball.spawn((
                            SpinTipDot,
                            NodeBundle {
                                style: Style {
                                    position_type: PositionType::Absolute,
                                    width: Val::Px(SPIN_DOT_PX),
                                    height: Val::Px(SPIN_DOT_PX),
                                    left: Val::Px(center_dot),
                                    top: Val::Px(center_dot),
                                    border: UiRect::all(Val::Px(1.5)),
                                    ..default()
                                },
                                background_color: BackgroundColor(Color::srgb(0.86, 0.16, 0.16)),
                                border_color: BorderColor(Color::WHITE),
                                border_radius: BorderRadius::all(Val::Percent(50.0)),
                                ..default()
                            },
                        ));
                    });

                panel.spawn((
                    SpinLabelText,
                    TextBundle::from_section(
                        "Center  •  R reset",
                        TextStyle {
                            font,
                            font_size: 11.5,
                            color: Color::srgba(0.90, 0.94, 0.99, 0.92),
                        },
                    ),
                ));
            });
        });
}

fn power_gradient_color(t: f32) -> Color {
    if t < 0.5 {
        let u = t * 2.0;
        Color::srgb(
            0.22 + (0.98 - 0.22) * u,
            0.86 + (0.78 - 0.86) * u,
            0.48 + (0.16 - 0.48) * u,
        )
    } else {
        let u = (t - 0.5) * 2.0;
        Color::srgb(
            0.98 + (0.95 - 0.98) * u,
            0.78 + (0.24 - 0.78) * u,
            0.16 + (0.24 - 0.16) * u,
        )
    }
}

pub(super) fn update_power_meter(
    shot_power_q: Query<&ShotPower>,
    mut fill_q: Query<(&mut Style, &mut BackgroundColor), With<PowerMeterFill>>,
    mut label_q: Query<&mut Text, With<PowerMeterValueText>>,
) {
    let Ok(shot_power) = shot_power_q.get_single() else {
        return;
    };

    let t = ((shot_power.0 - SHOT_POWER_MIN) / (SHOT_POWER_MAX - SHOT_POWER_MIN)).clamp(0.0, 1.0);
    let color = power_gradient_color(t);

    if let Ok((mut style, mut bg)) = fill_q.get_single_mut() {
        style.width = Val::Percent(t * 100.0);
        bg.0 = color;
    }

    if let Ok(mut text) = label_q.get_single_mut() {
        text.sections[0].value = format!("{:.0}%", t * 100.0);
        text.sections[0].style.color = color;
    }
}

pub (super) fn update_spin_widget(
    mut spin: ResMut<SpinSelection>,
    mouse: Res<ButtonInput<MouseButton>>,
    keys: Res<ButtonInput<KeyCode>>,
    panel_q: Query<&RelativeCursorPosition, (With<SpinPanelRoot>, Without<SpinBallPad>)>,
    pad_q: Query<&RelativeCursorPosition, (With<SpinBallPad>, Without<SpinPanelRoot>)>,
    mut dot_q: Query<&mut Style, With<SpinTipDot>>,
    mut label_q: Query<&mut Text, With<SpinLabelText>>,
) {
    let over_panel = panel_q.get_single().map_or(false, |rcp| rcp.mouse_over());
    let pad_rcp = pad_q.get_single().ok();
    let over_pad = pad_rcp.map_or(false, |rcp| rcp.mouse_over());

    if keys.just_pressed(KeyCode::KeyR) || (over_panel && mouse.just_pressed(MouseButton::Right)) {
        spin.reset();
    }

    if over_pad && mouse.just_pressed(MouseButton::Left) {
        spin.dragging = true;
    }
    if !mouse.pressed(MouseButton::Left) {
        spin.dragging = false;
    }

    if spin.dragging {
        if let Some(norm) = pad_rcp.and_then(|rcp| rcp.normalized) {
            // RelativeCursorPosition.normalized is (0,0) top-left to (1,1) bottom-right
            let raw = Vec2::new((norm.x - 0.5) * 2.0, (0.5 - norm.y) * 2.0);
            spin.offset = raw.clamp_length_max(MAX_SPIN_RADIUS);
        }
    }

    spin.pointer_captured = over_panel || spin.dragging;

    if let Ok(mut dot_style) = dot_q.get_single_mut() {
        let left = (0.5 + spin.offset.x * 0.5) * SPIN_INNER_PX - SPIN_DOT_PX * 0.5;
        let top = (0.5 - spin.offset.y * 0.5) * SPIN_INNER_PX - SPIN_DOT_PX * 0.5;
        dot_style.left = Val::Px(left);
        dot_style.top = Val::Px(top);
    }

    if let Ok(mut label) = label_q.get_single_mut() {
        label.sections[0].value = format!("{}  •  R reset", spin.label());
    }
}

pub (super) fn compute_shot_angvel(direction: Vec3, power: f32, spin_offset: Vec2) -> Vec3 {
    let dir = Vec3::new(direction.x, 0.0, direction.z).normalize_or_zero();
    if dir.length_squared() < 1e-6 || spin_offset.length_squared() < 1e-6 {
        return Vec3::ZERO;
    }
    let right = dir.cross(Vec3::Y).normalize_or_zero();
    let base_omega = power / CUE_BALL_RADIUS;
    // Follow (+y) rolls forward around -right; Draw (-y) backspins around +right
    let follow_draw = -right * (spin_offset.y * base_omega * 1.45);
    // Right English (+x) spins CCW from above (+Y); Left English (-x) spins CW (-Y)
    let side_english = Vec3::Y * (spin_offset.x * base_omega * 1.15);
    follow_draw + side_english
}

fn player_label(who: WhoseMove) -> &'static str {
    match who {
        WhoseMove::Player1 => "Player 1",
        WhoseMove::Player2 => "Player 2",
    }
}

fn opposite_player(who: WhoseMove) -> WhoseMove {
    match who {
        WhoseMove::Player1 => WhoseMove::Player2,
        WhoseMove::Player2 => WhoseMove::Player1,
    }
}

fn lowest_ball_number(balls: &HashSet<u32>) -> Option<u32> {
    balls.iter().copied().min()
}

fn update_expository_hud(
    time: Res<Time>,
    gamestate: Res<GameState>,
    mut net: ResMut<NetworkLifecycle>,
    mut tracker: ResMut<ExpositoryTracker>,
    mut exit: EventWriter<AppExit>,
    mut banner_q: Query<(&mut BackgroundColor, &mut BorderColor), With<EphemeralBannerRoot>>,
    mut headline_q: Query<
        &mut Text,
        (
            With<EphemeralHeadlineText>,
            Without<EphemeralSubtitleText>,
            Without<PersistentStatusText>,
            Without<SpinLabelText>,
        ),
    >,
    mut subtitle_q: Query<
        &mut Text,
        (
            With<EphemeralSubtitleText>,
            Without<EphemeralHeadlineText>,
            Without<PersistentStatusText>,
            Without<SpinLabelText>,
        ),
    >,
    mut status_q: Query<
        &mut Text,
        (
            With<PersistentStatusText>,
            Without<EphemeralHeadlineText>,
            Without<EphemeralSubtitleText>,
            Without<SpinLabelText>,
        ),
    >,
) {
    tracker.elapsed += time.delta_seconds();

    if let Some(ref mut remaining) = tracker.end_exit_timer {
        *remaining -= time.delta_seconds();
        if *remaining <= 0.0 {
            exit.send(AppExit::Success);
            tracker.end_exit_timer = None;
        }
    }

    // 1. Handle unexpected WebSocket disconnect before GameEnded
    if net.closed_unexpectedly && !tracker.match_ended {
        tracker.match_ended = true;
        tracker.push(
            "OPPONENT DISCONNECTED",
            "The match server closed the connection.",
            Color::srgb(0.96, 0.32, 0.32),
            10.0,
        );
        let _ = js_on_game_finished("Opponent Disconnected", "Your opponent left the match.");
        tracker.end_exit_timer = Some(0.25);
    } else if let Some(err) = net.last_error.take() {
        tracker.push(
            "CONNECTION ISSUE",
            err,
            Color::srgb(0.96, 0.45, 0.25),
            4.5,
        );
    }

    // 2. Analyze GameState transitions once the first rack arrives
    if !gamestate.balls.is_empty() && !tracker.match_ended {
        let current_objects: HashSet<u32> = gamestate
            .balls
            .iter()
            .filter(|b| !b.is_cue)
            .map(|b| b.number)
            .collect();
        let cue_present = gamestate.balls.iter().any(|b| b.is_cue);
        let lowest = lowest_ball_number(&current_objects);

        if !tracker.initialized {
            tracker.initialized = true;
            tracker.prev_phase = gamestate.phase.clone();
            tracker.prev_whose_move = gamestate.whose_move.clone();
            tracker.prev_object_balls = current_objects.clone();
            tracker.prev_cue_present = cue_present;

            let target_str = lowest
                .map(|n| format!("{n}-Ball"))
                .unwrap_or_else(|| "1-Ball".into());
            let title = if current_objects.len() == 9 {
                format!(
                    "{} TO BREAK",
                    player_label(gamestate.whose_move.clone()).to_uppercase()
                )
            } else {
                format!(
                    "{}'S TURN",
                    player_label(gamestate.whose_move.clone()).to_uppercase()
                )
            };
            tracker.push(
                title,
                format!("Target: {target_str}  •  Aim with Mouse, press SPACE to shoot"),
                Color::srgb(0.35, 0.80, 1.0),
                4.2,
            );
        } else {
            // A. Detect newly pocketed object balls
            let mut newly_pocketed: Vec<u32> = tracker
                .prev_object_balls
                .difference(&current_objects)
                .copied()
                .collect();
            newly_pocketed.sort_unstable();

            if !newly_pocketed.is_empty() {
                if newly_pocketed.contains(&9) {
                    tracker.push(
                        "9-BALL POCKETED!",
                        "Waiting for balls to settle...",
                        Color::srgb(1.0, 0.84, 0.20),
                        3.5,
                    );
                } else if newly_pocketed.len() == 1 {
                    let b = newly_pocketed[0];
                    tracker.push(
                        format!("{b}-BALL POCKETED!"),
                        format!(
                            "{} stays at the table if the shot is clean",
                            player_label(gamestate.whose_move.clone())
                        ),
                        Color::srgb(0.30, 0.88, 0.52),
                        2.8,
                    );
                } else {
                    let list = newly_pocketed
                        .iter()
                        .map(|n| n.to_string())
                        .collect::<Vec<_>>()
                        .join(", ");
                    tracker.push(
                        format!("{} BALLS POCKETED!", newly_pocketed.len()),
                        format!("Balls {list} dropped"),
                        Color::srgb(0.30, 0.88, 0.52),
                        3.0,
                    );
                }
            }

            // B. Detect cue ball scratch mid-shot
            if tracker.prev_cue_present && !cue_present && gamestate.phase == GamePhase::InMotion {
                tracker.cue_scratched_this_shot = true;
                tracker.push(
                    "SCRATCH!",
                    "Cue ball pocketed — opponent will receive Ball-in-Hand",
                    Color::srgb(0.96, 0.34, 0.34),
                    3.2,
                );
            }

            // C. Detect phase transitions
            if gamestate.phase != tracker.prev_phase {
                match gamestate.phase {
                    GamePhase::InMotion => {
                        tracker.cue_scratched_this_shot = false;
                    }
                    GamePhase::BallInHand => {
                        let shooter = player_label(gamestate.whose_move.clone());
                        let (title, reason) = if tracker.cue_scratched_this_shot || !cue_present {
                            (
                                format!("SCRATCH — {shooter} BALL IN HAND").to_uppercase(),
                                "Cue ball pocketed • Move cursor to place, press A to confirm",
                            )
                        } else {
                            (
                                format!("FOUL — {shooter} BALL IN HAND").to_uppercase(),
                                "Illegal first contact • Move cursor to place, press A to confirm",
                            )
                        };
                        tracker.push(title, reason, Color::srgb(1.0, 0.62, 0.22), 4.5);
                        tracker.cue_scratched_this_shot = false;
                    }
                    GamePhase::PreShot => {
                        let shooter = player_label(gamestate.whose_move.clone());
                        let target_str = lowest
                            .map(|n| format!("{n}-Ball"))
                            .unwrap_or_else(|| "9-Ball".into());

                        if tracker.prev_phase == GamePhase::BallInHand {
                            tracker.push(
                                format!("CUE BALL PLACED — {shooter}").to_uppercase(),
                                format!(
                                    "Target: {target_str}  •  Aim with Mouse, press SPACE to shoot"
                                ),
                                Color::srgb(0.40, 0.82, 1.0),
                                3.0,
                            );
                        } else if lowest == Some(9) && !tracker.announced_match_ball {
                            tracker.announced_match_ball = true;
                            tracker.push(
                                format!("MATCH BALL — {shooter} ON THE 9").to_uppercase(),
                                "Pocket the 9-Ball cleanly to win the rack!",
                                Color::srgb(1.0, 0.84, 0.20),
                                4.0,
                            );
                        } else if gamestate.whose_move == tracker.prev_whose_move {
                            tracker.push(
                                format!("NICE SHOT — {shooter} CONTINUES").to_uppercase(),
                                format!("Next target: {target_str}  •  Press SPACE to shoot"),
                                Color::srgb(0.32, 0.88, 0.56),
                                3.0,
                            );
                        } else {
                            tracker.push(
                                format!("{shooter}'S TURN").to_uppercase(),
                                format!(
                                    "Target: {target_str}  •  Aim with Mouse, press SPACE to shoot"
                                ),
                                Color::srgb(0.45, 0.78, 1.0),
                                3.2,
                            );
                        }
                        tracker.cue_scratched_this_shot = false;
                    }
                    GamePhase::GameEnded => {
                        tracker.match_ended = true;
                        let scratched_on_nine = tracker.cue_scratched_this_shot || !cue_present;
                        let (winner, reason) = if scratched_on_nine {
                            let w = opposite_player(gamestate.whose_move.clone());
                            (
                                w,
                                format!(
                                    "{} scratched on the 9-ball",
                                    player_label(gamestate.whose_move.clone())
                                ),
                            )
                        } else {
                            (
                                gamestate.whose_move.clone(),
                                "9-ball pocketed cleanly".to_string(),
                            )
                        };

                        let win_title = format!("{} Wins!", player_label(winner));
                        tracker.push(
                            win_title.to_uppercase(),
                            reason.clone(),
                            Color::srgb(1.0, 0.84, 0.22),
                            10.0,
                        );
                        let _ = js_on_game_finished(&win_title, &reason);
                        tracker.end_exit_timer = Some(0.25);
                    }
                    GamePhase::PostShot => {}
                }
            }

            tracker.prev_phase = gamestate.phase.clone();
            tracker.prev_whose_move = gamestate.whose_move.clone();
            tracker.prev_object_balls = current_objects;
            tracker.prev_cue_present = cue_present;
        }
    }

    // 3. Apply animated alpha & text to ephemeral banner
    let alpha = tracker.alpha();
    if let Ok((mut bg, mut border)) = banner_q.get_single_mut() {
        bg.0 = Color::srgba(0.06, 0.09, 0.14, 0.84 * alpha);
        let acc = tracker.accent.to_srgba();
        border.0 = Color::srgba(acc.red, acc.green, acc.blue, 0.80 * alpha);
    }
    if let Ok(mut text) = headline_q.get_single_mut() {
        let acc = tracker.accent.to_srgba();
        text.sections[0].value = tracker.headline.clone();
        text.sections[0].style.color = Color::srgba(
            0.65 + 0.35 * acc.red,
            0.65 + 0.35 * acc.green,
            0.65 + 0.35 * acc.blue,
            alpha,
        );
    }
    if let Ok(mut text) = subtitle_q.get_single_mut() {
        text.sections[0].value = tracker.subtitle.clone();
        text.sections[0].style.color = Color::srgba(0.84, 0.90, 0.97, 0.95 * alpha);
    }

    // 4. Update compact persistent status pill
    if let Ok(mut status_text) = status_q.get_single_mut() {
        if !tracker.initialized {
            status_text.sections[0].value = if net.opened {
                "Connected • Waiting for rack...".into()
            } else {
                "Connecting to server...".into()
            };
        } else {
            let lowest_str = lowest_ball_number(&tracker.prev_object_balls)
                .map(|n| format!("{n}-Ball"))
                .unwrap_or_else(|| "Done".into());
            let phase_str = match gamestate.phase {
                GamePhase::PreShot => "Aim & Shoot (SPACE)",
                GamePhase::BallInHand => "Ball-in-Hand (Press A)",
                GamePhase::InMotion | GamePhase::PostShot => "Balls in Motion",
                GamePhase::GameEnded => "Match Complete",
            };
            status_text.sections[0].value = format!(
                "{}  |  Target: {}  |  {}",
                player_label(gamestate.whose_move.clone()),
                lowest_str,
                phase_str
            );
        }
    }
}

// --- Network and State Handling ---

fn connect_to_server(commands: &mut Commands, url: &str, token: &str) {
    let full_url = format!("{}?token={}", url, token);
    match ewebsock::connect(full_url, ewebsock::Options::default()) {
        Ok((sender, receiver)) => {
            commands.insert_resource(NetworkClient { sender, receiver });
        }
        Err(e) => eprintln!("Failed to connect: {}", e),
    }
}

fn handle_network(
    mut client: Option<ResMut<NetworkClient>>,
    mut game_state: ResMut<GameState>,
    mut net: ResMut<NetworkLifecycle>,
) {
    if let Some(client) = client.as_mut() {
        while let Some(event) = client.receiver.try_recv() {
            match event {
                WsEvent::Opened => {
                    net.opened = true;
                }
                WsEvent::Message(WsMessage::Binary(data)) => {
                    if let Ok(new_state) = bincode::deserialize::<GameState>(&data) {
                        *game_state = new_state;
                    }
                }
                WsEvent::Message(WsMessage::Text(text)) => {
                    println!("Server says: {}", text);
                }
                WsEvent::Error(e) => {
                    net.last_error = Some(e);
                }
                WsEvent::Closed => {
                    if game_state.phase != GamePhase::GameEnded {
                        net.closed_unexpectedly = true;
                    }
                }
                _ => {}
            }
        }
    }
}

fn should_show_player_shot_controls(current_gamestate: Res<GameState>) -> bool {
    current_gamestate.should_show_shot_controls
}

fn should_not_show_player_shot_controls(gamestate: Res<GameState>) -> bool {
    !gamestate.should_show_shot_controls
}

fn render_gamestate(
    mut commands: Commands,
    gamestate: Res<GameState>,
    cue_ball_query: Query<Entity, With<CueBall>>,
    pool_ball_query: Query<(Entity, &PoolBalls)>,
    floating_number_query: Query<(Entity, &FloatingNumber)>,
) {
    for i in &gamestate.balls {
        if i.is_cue {
            if let Ok(cue_ball) = cue_ball_query.get_single() {
                commands
                    .entity(cue_ball)
                    .insert(TransformBundle::from_transform(Transform {
                        translation: i.position,
                        rotation: i.rotation,
                        ..default()
                    }));
            }
        } else if let Some(pool_ball) = pool_ball_query
            .iter()
            .find(|(_, pool_ball)| pool_ball.0 == i.number)
        {
            commands
                .entity(pool_ball.0)
                .insert(TransformBundle::from_transform(Transform {
                    translation: i.position,
                    rotation: i.rotation,
                    ..default()
                }));
        }
    }

    if gamestate.balls.is_empty() {
        return;
    }

    for (entity, pool_ball) in pool_ball_query.iter() {
        let exists_on_server = gamestate
            .balls
            .iter()
            .any(|ball_data| !ball_data.is_cue && ball_data.number == pool_ball.0);

        if !exists_on_server {
            if let Some((floating_number_entity, _)) = floating_number_query
                .iter()
                .find(|(_, number)| number.0 as u32 == pool_ball.0)
            {
                commands.entity(floating_number_entity).despawn_recursive();
            }
            commands.entity(entity).despawn_recursive();
        }
    }

    let cue_exists_on_server = gamestate.balls.iter().any(|ball_data| ball_data.is_cue);
    if !cue_exists_on_server || gamestate.phase == GamePhase::BallInHand {
        if let Ok(cue_ball) = cue_ball_query.get_single() {
            commands
                .entity(cue_ball)
                .insert(TransformBundle::from_transform(Transform {
                    translation: Vec3::Y * 4.0,
                    ..default()
                }));
        }
    }
}

fn set_correct_object_ball_after_shot_in_nine_ball(
    ball_query: Query<&PoolBalls>,
    mut correct_ball_setter: ResMut<NextState<CorrectObjectBall>>,
) {
    let mut lowest = 10;
    for i in ball_query.iter() {
        if i.0 < lowest {
            lowest = i.0;
        }
    }
    correct_ball_setter.set(CorrectObjectBall(PoolBalls(lowest)));
}

fn query_target_ball_torus_in_nine_ball(
    mut commands: Commands,
    lowest_numbered_ball: Res<State<CorrectObjectBall>>,
    torus_query: Query<(Entity, &Transform), With<TargetBallTorus>>,
    pool_ball_query: Query<(&PoolBalls, &Transform)>,
) {
    let lowest_num = lowest_numbered_ball.0 .0;
    for (ball, transform) in pool_ball_query.iter() {
        if ball.0 == lowest_num {
            for (torus, torus_transform) in torus_query.iter() {
                commands.entity(torus).insert(TransformBundle::from(Transform {
                    translation: transform.translation,
                    rotation: torus_transform.rotation,
                    ..default()
                }));
            }
            break;
        }
    }
}

// --- Ball Spawning ---

pub (super) fn ball_color(n: usize) -> Color {
    match n {
        1 | 9 => Color::srgb(0.98, 0.85, 0.12),
        2 => Color::srgb(0.08, 0.25, 0.88),
        3 => Color::srgb(0.88, 0.12, 0.12),
        4 => Color::srgb(0.45, 0.10, 0.62),
        5 => Color::srgb(0.96, 0.44, 0.08),
        6 => Color::srgb(0.08, 0.62, 0.22),
        7 => Color::srgb(0.48, 0.08, 0.10),
        8 => Color::srgb(0.06, 0.06, 0.07),
        _ => Color::WHITE,
    }
}

fn spawn_pool_balls(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    commands
        .spawn(CueBall)
        .insert(MaterialMeshBundle {
            mesh: meshes.add(Sphere::new(CUE_BALL_RADIUS)),
            material: materials.add(StandardMaterial {
                base_color: Color::srgb(0.97, 0.96, 0.92),
                perceptual_roughness: 0.12,
                reflectance: 0.6,
                ..default()
            }),
            ..default()
        })
        .insert(Collider::ball(CUE_BALL_RADIUS))
        .insert(Sensor)
        .insert(Transform::from_translation(Vec3::new(
            0.0,
            CUE_BALL_RADIUS,
            0.0,
        )));

    for i in 1usize..=9usize {
        let color = ball_color(i);
        commands
            .spawn(PoolBalls(i as u32))
            .insert(MaterialMeshBundle {
                mesh: meshes.add(Sphere::new(STANDARD_BALL_RADIUS)),
                material: materials.add(StandardMaterial {
                    base_color: color,
                    perceptual_roughness: 0.14,
                    reflectance: 0.55,
                    metallic: 0.0,
                    ..default()
                }),
                transform: Transform::from_translation(Vec3::new(0.0, STANDARD_BALL_RADIUS, 0.0)),
                ..default()
            })
            .insert(Collider::ball(STANDARD_BALL_RADIUS));
    }
}

// --- Input/Aiming Logic ---

pub (super) fn get_vec3_of_local_cursor_position_from_global(
    camera: &Camera,
    camera_transform: &GlobalTransform,
    window: &Window,
) -> std::result::Result<Vec3, ()> {
    let ground_transform = Transform::from_translation(Vec3::ZERO);
    let Some(cursor_position) = window.cursor_position() else {
        return Err(());
    };
    let plane_origin = Vec3::new(0.0, STANDARD_BALL_RADIUS, 0.0);
    let plane = InfinitePlane3d::new(Vec3::Y);
    let Some(ray) = camera.viewport_to_world(camera_transform, cursor_position) else {
        return Err(());
    };
    let Some(distance) = ray.intersect_plane(plane_origin, plane) else {
        return Err(());
    };
    let global_cursor = ray.get_point(distance);
    let inverse_transform_matrix = ground_transform.compute_matrix().inverse();
    Ok(inverse_transform_matrix.transform_point3(global_cursor))
}

fn despawn_aimer_polyline(
    mut commands: Commands,
    aimer_query: Query<Entity, With<Aimer>>,
    ball_reaction_angle_query: Query<Entity, With<BallReactionVector>>,
    reaction_angle_query: Query<Entity, With<ContactAngleVisual>>,
    shot_power_query: Query<Entity, With<ShotPower>>,
) {
    if let Ok(aimer) = aimer_query.get_single() {
        commands.entity(aimer).remove::<Collider>();
    }
    if let Ok(angle) = ball_reaction_angle_query.get_single() {
        commands.entity(angle).remove::<Collider>();
    }
    if let Ok(reaction_angle) = reaction_angle_query.get_single() {
        commands.entity(reaction_angle).remove::<Collider>();
    }
    if let Ok(shot_power) = shot_power_query.get_single() {
        commands.entity(shot_power).remove::<Collider>();
    }
}

fn ball_in_hand(
    connection_ticket: Res<ConnectionTicket>,
    mut network_client: ResMut<NetworkClient>,
    gamestate: Res<GameState>,
    spin: Res<SpinSelection>,
    camera_query: Query<(&Camera, &GlobalTransform), With<MyGameCamera>>,
    keys: Res<ButtonInput<KeyCode>>,
    q_window: Query<&Window, With<PrimaryWindow>>,
) {
    if spin.pointer_captured || gamestate.phase != GamePhase::BallInHand {
        return;
    }

    let window = q_window.single();
    let (camera, camera_transform) = camera_query.single();
    if let Ok(local_cursor) =
        get_vec3_of_local_cursor_position_from_global(camera, camera_transform, window)
    {
        if keys.just_pressed(KeyCode::KeyA) {
            let message = ClientMessage::BallPlacement {
                position: local_cursor,
                token: connection_ticket.handoff_token.clone(),
            };
            let payload = bincode::serialize(&message).unwrap();
            network_client.sender.send(WsMessage::Binary(payload));
        }
    }
}

fn aim_system(
    connection_ticket: Res<ConnectionTicket>,
    mut network_client: ResMut<NetworkClient>,
    gamestate: Res<GameState>,
    mut spin: ResMut<SpinSelection>,
    shot_power_query: Query<(Entity, &ShotPower)>,
    cue_ball_query: Query<(&Transform, Entity), With<CueBall>>,
    pool_ball_query: Query<(Entity, &Transform), With<PoolBalls>>,
    ball_reaction_angle_query: Query<Entity, With<BallReactionVector>>,
    reaction_angle_query: Query<Entity, With<ContactAngleVisual>>,
    rapier_context: Res<RapierContext>,
    mut commands: Commands,
    keys: Res<ButtonInput<KeyCode>>,
    camera_query: Query<(&Camera, &GlobalTransform), With<MyGameCamera>>,
    q_window: Query<&Window, With<PrimaryWindow>>,
    aimer_query: Query<Entity, With<Aimer>>,
) {
    if spin.pointer_captured {
        return;
    }

    let (_, shot_power) = shot_power_query.single();
    let window = q_window.single();
    let (camera, camera_transform) = camera_query.single();
    let Ok(local_cursor) =
        get_vec3_of_local_cursor_position_from_global(camera, camera_transform, window)
    else {
        return;
    };

    if let Ok((cue_ball, cue_ball_entity)) = cue_ball_query.get_single() {
        if let Ok(aimer) = aimer_query.get_single() {
            let direction_of_aimer = Vec3::new(local_cursor.x, STANDARD_BALL_RADIUS, local_cursor.z)
                - cue_ball.translation;

            if let Ok(reaction_angle) = reaction_angle_query.get_single() {
                if let Some((collider_entity, shape_hit)) = rapier_context.cast_shape(
                    cue_ball.translation,
                    Quat::default(),
                    direction_of_aimer,
                    &Collider::ball(STANDARD_BALL_RADIUS),
                    ShapeCastOptions {
                        compute_impact_geometry_on_penetration: false,
                        max_time_of_impact: f32::MAX,
                        stop_at_penetration: false,
                        target_distance: 0.0,
                    },
                    QueryFilter::new()
                        .exclude_rigid_body(cue_ball_entity)
                        .exclude_sensors(),
                ) {
                    if let Some(details) = shape_hit.details {
                        let end_point = details.witness1;
                        if let Ok(ball_reaction_vector_entity) =
                            ball_reaction_angle_query.get_single()
                        {
                            if let Ok((_, contact_ball_transform)) =
                                pool_ball_query.get(collider_entity)
                            {
                                let aim_dir = direction_of_aimer.normalize_or_zero();
                                let ghost_ball_center =
                                    cue_ball.translation + (aim_dir * shape_hit.time_of_impact);
                                let object_travel_dir = details.normal2.normalize_or_zero();
                                let parallel_component =
                                    aim_dir.dot(object_travel_dir) * object_travel_dir;
                                let cue_deflection_dir =
                                    (aim_dir - parallel_component).normalize_or_zero();

                                commands.entity(aimer).insert(Collider::polyline(
                                    vec![cue_ball.translation, ghost_ball_center],
                                    Some(vec![[0, 1]]),
                                ));

                                let object_center = contact_ball_transform.translation;
                                commands.entity(ball_reaction_vector_entity).insert(
                                    Collider::polyline(
                                        vec![
                                            object_center,
                                            object_center + object_travel_dir * 3.0,
                                        ],
                                        Some(vec![[0, 1]]),
                                    ),
                                );

                                commands.entity(reaction_angle).insert(Collider::polyline(
                                    vec![
                                        ghost_ball_center,
                                        ghost_ball_center + cue_deflection_dir * 2.0,
                                    ],
                                    Some(vec![[0, 1]]),
                                ));
                            } else {
                                commands.entity(ball_reaction_vector_entity).insert(
                                    Collider::polyline(
                                        vec![
                                            cue_ball.translation,
                                            cue_ball.translation
                                                - direction_of_aimer.normalize_or_zero() * 1.25,
                                        ],
                                        Some(vec![[0, 1]]),
                                    ),
                                );
                            }
                        }

                        commands.entity(aimer).insert(Collider::polyline(
                            vec![cue_ball.translation, end_point],
                            Some(vec![[0, 1]]),
                        ));
                        let cue_reaction_vector = (details.normal2.normalize_or_zero()
                            - direction_of_aimer.normalize_or_zero())
                            * direction_of_aimer.length();
                        commands.entity(reaction_angle).insert(Collider::polyline(
                            vec![
                                end_point - CUE_BALL_RADIUS * direction_of_aimer,
                                end_point - cue_reaction_vector * 0.25,
                            ],
                            Some(vec![[0, 1]]),
                        ));
                    }
                } else {
                    commands.entity(aimer).insert(Collider::polyline(
                        vec![
                            cue_ball.translation,
                            cue_ball.translation + direction_of_aimer.normalize_or_zero() * 1.25,
                        ],
                        Some(vec![[0, 1]]),
                    ));
                    commands.entity(reaction_angle).insert(Collider::polyline(
                        vec![local_cursor, local_cursor],
                        Some(vec![[0, 1]]),
                    ));
                    if let Ok(ball_reaction_vector_entity) = ball_reaction_angle_query.get_single()
                    {
                        commands
                            .entity(ball_reaction_vector_entity)
                            .insert(Collider::polyline(
                                vec![local_cursor, local_cursor],
                                Some(vec![[0, 1]]),
                            ));
                    }
                }
            }
        }

        if keys.just_pressed(KeyCode::Space) && gamestate.phase == GamePhase::PreShot {
            let local_cursor_pos = Vec3::new(local_cursor.x, STANDARD_BALL_RADIUS, local_cursor.z);
            let mut direction_vector = local_cursor_pos - cue_ball.translation;
            direction_vector.y = 0.0;
            let dir = direction_vector.normalize_or_zero();
            let power = shot_power.0 * 1.25;
            let angvel = compute_shot_angvel(dir, power, spin.offset);

            let message = ClientMessage::Shot {
                power,
                direction: dir,
                angvel,
                token: connection_ticket.handoff_token.clone(),
            };
            let payload = bincode::serialize(&message).unwrap();
            network_client.sender.send(WsMessage::Binary(payload));
            spin.reset();
        }
    }
}

// --- Visual/Cosmetic Logic ---

pub (super) fn rotate_torus(mut query: Query<&mut Transform, With<TargetBallTorus>>, time: Res<Time>) {
    let mut counter = 1.0;
    for mut transform in &mut query {
        transform.rotate_y(time.delta_seconds() / 0.25 * counter);
        transform.rotate_x(time.delta_seconds() / 0.25 * counter);
        transform.rotate_z(time.delta_seconds() / 0.25 * counter);
        counter *= -1.0;
    }
}

fn setup_numbers_above_pool_balls(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    ball_query: Query<(Entity, &PoolBalls)>,
) {
    let mut generator = MeshGenerator::new(FONT_BYTES);
    let decal_radius = 0.011;
    let circle_mesh_handle = meshes.add(Circle::new(decal_radius));

    let circle_material_handle = materials.add(StandardMaterial {
        base_color: Color::WHITE,
        perceptual_roughness: 0.8,
        unlit: true,
        depth_bias: 10.0,
        ..default()
    });

    let text_material_handle = materials.add(StandardMaterial {
        base_color: Color::BLACK,
        unlit: true,
        depth_bias: 20.0,
        ..default()
    });

    for (ball_entity, pool_ball) in ball_query.iter() {
        let number_str = pool_ball.0.to_string();
        let text_scale = Mat4::from_scale(Vec3::new(0.025, 0.025, 0.0001));
        let text_mesh: MeshText = generator
            .generate_section(&number_str, false, Some(&text_scale.to_cols_array()))
            .unwrap();

        let positions: Vec<[f32; 3]> = text_mesh
            .vertices
            .chunks(3)
            .map(|c| [c[0], c[1], c[2]])
            .collect();

        let mut min_x = f32::MAX;
        let mut max_x = f32::MIN;
        let mut min_y = f32::MAX;
        let mut max_y = f32::MIN;
        for pos in &positions {
            min_x = min_x.min(pos[0]);
            max_x = max_x.max(pos[0]);
            min_y = min_y.min(pos[1]);
            max_y = max_y.max(pos[1]);
        }

        let width = max_x - min_x;
        let height = max_y - min_y;
        let center_offset = Vec3::new(-min_x - width / 2.0, -min_y - height / 2.0, 0.0);

        let uvs = vec![[0f32, 0f32]; positions.len()];
        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::RENDER_WORLD,
        );
        mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
        mesh.compute_flat_normals();
        let text_mesh_handle = meshes.add(mesh);

        let spawn_label = |parent: &mut ChildBuilder, translation: Vec3, rotation: Quat| {
            parent
                .spawn(MaterialMeshBundle {
                    mesh: circle_mesh_handle.clone(),
                    material: circle_material_handle.clone(),
                    transform: Transform::from_translation(translation).with_rotation(rotation),
                    ..default()
                })
                .with_children(|circle_parent| {
                    circle_parent.spawn(MaterialMeshBundle {
                        mesh: text_mesh_handle.clone(),
                        material: text_material_handle.clone(),
                        transform: Transform::from_translation(
                            center_offset + Vec3::new(0.0, 0.0, 0.0002),
                        ),
                        ..default()
                    });
                });
        };

        commands.entity(ball_entity).with_children(|parent| {
            spawn_label(
                parent,
                Vec3::new(0.0, 0.0, STANDARD_BALL_RADIUS),
                Quat::IDENTITY,
            );
            spawn_label(
                parent,
                Vec3::new(0.0, 0.0, -STANDARD_BALL_RADIUS),
                Quat::from_rotation_y(std::f32::consts::PI),
            );
        });
    }
}

pub (super) fn increase_shot_power(mut shot_power_query: Query<(Entity, &mut ShotPower)>) {
    if let Ok((_, mut shot_power)) = shot_power_query.get_single_mut() {
        if shot_power.1 {
            shot_power.0 += 0.02;
        } else {
            shot_power.0 -= 0.02;
        }
        if shot_power.0 >= 4.5 {
            shot_power.1 = false;
        }
        if shot_power.0 <= 2.0 {
            shot_power.1 = true;
        }
        if shot_power.0 >= 2.50 && shot_power.1 {
            shot_power.0 += 0.02;
        }
        if shot_power.0 >= 2.75 && shot_power.1 {
            shot_power.0 += 0.02;
        }
        if shot_power.0 >= 2.50 && !shot_power.1 {
            shot_power.0 -= 0.02;
        }
        if shot_power.0 >= 2.75 && !shot_power.1 {
            shot_power.0 -= 0.02;
        }
    }
}

fn display_shot_power(
    mut commands: Commands,
    spin: Res<SpinSelection>,
    shot_power_query: Query<(Entity, &ShotPower)>,
    camera_query: Query<(&Camera, &GlobalTransform), With<MyGameCamera>>,
    gamestate: Res<GameState>,
    q_window: Query<&Window, With<PrimaryWindow>>,
) {
    if spin.pointer_captured {
        return;
    }

    if let Some(cue_ball_data) = gamestate.balls.iter().find(|b| b.is_cue) {
        let cue_ball_transform = Transform::from_translation(cue_ball_data.position);
        let window = q_window.single();
        let (camera, camera_transform) = camera_query.single();
        let Ok(local_cursor) =
            get_vec3_of_local_cursor_position_from_global(camera, camera_transform, window)
        else {
            return;
        };

        let end_point_one = Vec3::new(local_cursor.x, STANDARD_BALL_RADIUS, local_cursor.z);
        let end_point_two = cue_ball_transform.translation;
        if let Ok((shot_power_entity, shot_power_itself)) = shot_power_query.get_single() {
            let mut direction = (end_point_two - end_point_one).normalize_or_zero();
            direction.y = 0.0;
            let projected_point = end_point_two - (shot_power_itself.0 + 0.002) * -direction;
            commands.entity(shot_power_entity).insert(Collider::polyline(
                vec![projected_point, cue_ball_transform.translation],
                Some(vec![[0, 1]]),
            ));
        }
    }
}
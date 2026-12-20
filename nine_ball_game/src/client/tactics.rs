use bevy::prelude::*;
use bevy::render::render_asset::RenderAssetUsages;
use bevy::render::render_resource::PrimitiveTopology;
use bevy::ui::RelativeCursorPosition;
use bevy::window::PrimaryWindow;
use bevy_rapier3d::prelude::*;
use meshtext::{MeshGenerator, MeshText, TextSection as _};
use std::collections::{HashSet, VecDeque};
use std::sync::Mutex;
use wasm_bindgen::prelude::*;

use crate::{
    ShotRecord, TacticBallSpec, TacticMode, TacticPayload, TacticResult, BALL_DAMPING,
    BALL_FRICTION_COEFF, BALL_MASS, BALL_RESTITUTION, CUE_BALL_RADIUS, DEFAULT_VELOCITY,
    FRICTION_COEFF, STANDARD_BALL_RADIUS, TABLE_FRICTION_COEFF, TABLE_LENGTH, TABLE_WIDTH,
    WALL_DIMENSIONS,
};

use super::{
    ball_color, compute_shot_angvel, get_vec3_of_local_cursor_position_from_global,
    increase_shot_power, rotate_torus, setup, setup_physics, update_spin_widget, update_power_meter, spawn_right_controls_hud, fit_camera_to_table, CueBall,
    MyGameCamera, PoolBalls, ShotPower, TargetBallTorus, FONT_BYTES, SpinSelection, SpinLabelText,
};

const EPS: f32 = 1e-2;
const MIN_SHOT_MOTION_SECS: f32 = 0.16;
const SPIN_BALL_PX: f32 = 104.0;
const SPIN_BORDER_PX: f32 = 2.0;
const SPIN_INNER_PX: f32 = SPIN_BALL_PX - SPIN_BORDER_PX * 2.0;
const SPIN_DOT_PX: f32 = 14.0;

// --- Command Queue (JS -> Persistent Bevy WASM App) ---
enum TacticCommand {
    Load(TacticPayload),
    Reset,
}

static TACTIC_CMD_QUEUE: Mutex<VecDeque<TacticCommand>> = Mutex::new(VecDeque::new());

// --- JS Interop Bridge (Notifies tactics.html) ---
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = window, js_name = onTacticFinished, catch)]
    fn js_on_tactic_finished(result_json: &str) -> Result<(), JsValue>;

    #[wasm_bindgen(js_namespace = window, js_name = onTacticHudUpdate, catch)]
    fn js_on_tactic_hud_update(
        shots_taken: u32,
        shots_left: i32,
        time_left_ms: i32,
        target_ball: u32,
    ) -> Result<(), JsValue>;
}

#[wasm_bindgen]
pub fn run_tactics_engine(canvas_id: String) {
    let mut app = App::new();

    app.add_plugins(DefaultPlugins.set(WindowPlugin {
        primary_window: Some(Window {
            canvas: Some(format!("#{}", canvas_id)),
            fit_canvas_to_parent: true,
            ..default()
        }),
        ..default()
    }));

    app.add_plugins(RapierPhysicsPlugin::<NoUserData>::default())
        .insert_resource(RapierConfiguration {
            gravity: Vec3::new(0.0, -9.81, 0.0),
            timestep_mode: TimestepMode::Fixed {
                dt: 1.0 / 60.0,
                substeps: 1,
            },
            physics_pipeline_active: true,
            query_pipeline_active: true,
            scaled_shape_subdivision: 2,
            force_update_from_transform_changes: false,
        })
        .insert_resource(AmbientLight {
            color: Color::srgb(0.95, 0.96, 1.0),
            brightness: 260.0,
        })
        .insert_resource(SpinSelection::default())
        .insert_resource(TacticSession::default())
        .insert_resource(TacticBannerState::default())
        .add_systems(
            Startup,
            (setup, setup_physics, setup_tactics_colliders, setup_tactics_hud),
        )
        .add_systems(
            Update,
            (
                poll_tactic_commands,
                tick_tactic_timers_and_hud.after(poll_tactic_commands),
                update_spin_widget,
                tactics_ball_in_hand.after(update_spin_widget),
                tactics_aim_and_shoot.after(update_spin_widget),
                increase_shot_power,
                update_power_meter.after(increase_shot_power),
                rotate_torus,
                update_target_torus,
                despawn_pocketed_tactic_balls,
                fit_camera_to_table,
            ),
        )
        .add_systems(
            PostUpdate,
            detect_first_contact.after(PhysicsSet::StepSimulation),
        )
        .add_systems(Last, evaluate_shot_completion);

    app.run();
}

#[wasm_bindgen]
pub fn load_tactic_json(payload_json: String) -> Result<(), JsValue> {
    let payload: TacticPayload =
        serde_json::from_str(&payload_json).map_err(|e| JsValue::from_str(&e.to_string()))?;
    if let Ok(mut q) = TACTIC_CMD_QUEUE.lock() {
        q.push_back(TacticCommand::Load(payload));
    }
    Ok(())
}

#[wasm_bindgen]
pub fn reset_tactic() {
    if let Ok(mut q) = TACTIC_CMD_QUEUE.lock() {
        q.push_back(TacticCommand::Reset);
    }
}

// --- Session State & Components ---
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum TacticPhase {
    #[default]
    Waiting,
    BallInHand,
    PreShot,
    InMotion,
    Finished,
}

#[derive(Component)]
struct TacticBallEntity;
#[derive(Component)]
struct TacticBannerRoot;
#[derive(Component)]
struct TacticHeadlineText;
#[derive(Component)]
struct TacticSubtitleText;
#[derive(Component)]
struct TacticStatusText;

#[derive(Resource, Default)]
struct TacticSession {
    active_payload: Option<TacticPayload>,
    phase: TacticPhase,
    shots_taken: u32,
    elapsed_secs: f32,
    time_remaining_secs: Option<f32>,
    shot_motion_elapsed: f32,
    hud_bridge_accum: f32,
    lowest_ball_at_shot_start: u32,
    object_balls_at_shot_start: HashSet<u32>,
    first_contact_made: bool,
    illegal_first_contact: bool,
    cue_scratched: bool,
    shot_log: Vec<ShotRecord>,
}

#[derive(Resource)]
struct TacticBannerState {
    headline: String,
    subtitle: String,
    accent: Color,
    elapsed: f32,
    hold: f32,
}

impl Default for TacticBannerState {
    fn default() -> Self {
        Self {
            headline: "TACTICS READY".into(),
            subtitle: "Select a mode to load your first rack".into(),
            accent: Color::srgb(0.45, 0.78, 1.0),
            elapsed: 0.0,
            hold: 5.0,
        }
    }
}

impl TacticBannerState {
    fn push(&mut self, h: impl Into<String>, s: impl Into<String>, accent: Color, hold: f32) {
        self.headline = h.into();
        self.subtitle = s.into();
        self.accent = accent;
        self.elapsed = 0.0;
        self.hold = hold;
    }

    fn alpha(&self) -> f32 {
        let fade_in = 0.20;
        let fade_out = 0.70;
        if self.elapsed < fade_in {
            (self.elapsed / fade_in).clamp(0.0, 1.0)
        } else if self.elapsed < fade_in + self.hold {
            1.0
        } else {
            (1.0 - (self.elapsed - fade_in - self.hold) / fade_out).clamp(0.0, 1.0)
        }
    }
}

// --- Local Table Colliders (Mirrors server/main.rs with CollisionGroups) ---
fn setup_tactics_colliders(mut commands: Commands) {
    // GROUP_2 = floor/ceiling (collides with GROUP_1 balls, ignored by GROUP_1 aimer shape-cast)
    let bed_groups = CollisionGroups::new(Group::GROUP_2, Group::GROUP_1);
    let wall_groups = CollisionGroups::new(Group::GROUP_1, Group::GROUP_1);

    // Slate playing bed (y = 0.0) & anti-pop ceiling (y = 5.0)
    for y in [0.0_f32, 5.0] {
        commands
            .spawn(RigidBody::Fixed)
            .insert(Collider::cuboid(TABLE_WIDTH, 0.0, TABLE_LENGTH))
            .insert(Friction::coefficient(TABLE_FRICTION_COEFF))
            .insert(bed_groups)
            .insert(TransformBundle::from(Transform::from_xyz(0.0, y, 0.0)));
    }

    let wall_restitution = Restitution {
        coefficient: 1.0,
        combine_rule: CoefficientCombineRule::Max,
    };

    // Four side rails
    for (sx, sz) in [(1.0, 1.0), (1.0, -1.0), (-1.0, 1.0), (-1.0, -1.0)] {
        commands
            .spawn(RigidBody::Fixed)
            .insert(Collider::cuboid(
                WALL_DIMENSIONS.half_size.x,
                WALL_DIMENSIONS.half_size.y,
                WALL_DIMENSIONS.half_size.z,
            ))
            .insert(Friction::coefficient(FRICTION_COEFF))
            .insert(wall_restitution)
            .insert(wall_groups)
            .insert(TransformBundle::from_transform(
                Transform::from_translation(Vec3::new(sx * TABLE_WIDTH, 0.0, sz * TABLE_WIDTH)),
            ));
    }

    // Two end rails
    for sz in [-1.0, 1.0] {
        commands
            .spawn(RigidBody::Fixed)
            .insert(Collider::cuboid(
                WALL_DIMENSIONS.half_size.z,
                WALL_DIMENSIONS.half_size.y,
                WALL_DIMENSIONS.half_size.x,
            ))
            .insert(Friction::coefficient(FRICTION_COEFF))
            .insert(wall_restitution)
            .insert(wall_groups)
            .insert(TransformBundle::from_transform(
                Transform::from_translation(Vec3::new(0.0, 0.0, sz * TABLE_LENGTH)),
            ));
    }
}

// --- HUD + Single-Window Spin Widget ---
fn setup_tactics_hud(mut commands: Commands, mut fonts: ResMut<Assets<Font>>) {
    let font = fonts.add(Font::try_from_bytes(FONT_BYTES.to_vec()).expect("valid Roboto font"));

    // Top-center ephemeral banner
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
                    TacticBannerRoot,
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
                        TacticHeadlineText,
                        TextBundle::from_section(
                            "TACTICS READY",
                            TextStyle {
                                font: font.clone(),
                                font_size: 22.0,
                                color: Color::WHITE,
                            },
                        )
                        .with_text_justify(JustifyText::Center),
                    ));
                    card.spawn((
                        TacticSubtitleText,
                        TextBundle::from_section(
                            "Select a mode to begin",
                            TextStyle {
                                font: font.clone(),
                                font_size: 13.5,
                                color: Color::srgba(0.84, 0.90, 0.97, 0.95),
                            },
                        )
                        .with_text_justify(JustifyText::Center),
                    ));
                });
        });

    // Bottom-left compact status pill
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
            background_color: BackgroundColor(Color::srgba(0.05, 0.08, 0.12, 0.78)),
            border_color: BorderColor(Color::srgba(0.75, 0.85, 0.98, 0.25)),
            border_radius: BorderRadius::all(Val::Px(8.0)),
            ..default()
        })
        .with_children(|pill| {
            pill.spawn((
                TacticStatusText,
                TextBundle::from_section(
                    "Waiting for tactic...",
                    TextStyle {
                        font: font.clone(),
                        font_size: 13.0,
                        color: Color::srgba(0.92, 0.96, 1.0, 0.92),
                    },
                ),
            ));
        });

   spawn_right_controls_hud(&mut commands, font);
}

// --- Dynamic Ball Spawning (With Number Decals) ---
fn spawn_cue_ball(
    commands: &mut Commands,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
    pos: Vec3,
) {
    let ball_groups = CollisionGroups::new(Group::GROUP_1, Group::GROUP_1 | Group::GROUP_2);
    commands
        .spawn((TacticBallEntity, CueBall))
        .insert(MaterialMeshBundle {
            mesh: meshes.add(Sphere::new(CUE_BALL_RADIUS)),
            material: materials.add(StandardMaterial {
                base_color: Color::srgb(0.97, 0.96, 0.92),
                perceptual_roughness: 0.12,
                reflectance: 0.6,
                ..default()
            }),
            transform: Transform::from_translation(pos),
            ..default()
        })
        .insert(RigidBody::Dynamic)
        .insert(Collider::ball(CUE_BALL_RADIUS))
        .insert(BALL_RESTITUTION)
        .insert(ColliderMassProperties::Mass(BALL_MASS))
        .insert(BALL_DAMPING)
        .insert(Friction::coefficient(BALL_FRICTION_COEFF))
        .insert(DEFAULT_VELOCITY)
        .insert(ball_groups)
        .insert(Ccd::enabled())
        .insert(ActiveEvents::COLLISION_EVENTS);
}

fn spawn_object_ball(
    commands: &mut Commands,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
    spec: &TacticBallSpec,
) {
    let ball_groups = CollisionGroups::new(Group::GROUP_1, Group::GROUP_1 | Group::GROUP_2);
    let pos = Vec3::new(spec.x, STANDARD_BALL_RADIUS, spec.z);

    let circle_mesh = meshes.add(Circle::new(0.011));
    let circle_mat = materials.add(StandardMaterial {
        base_color: Color::WHITE,
        perceptual_roughness: 0.8,
        unlit: true,
        depth_bias: 10.0,
        ..default()
    });
    let text_mat = materials.add(StandardMaterial {
        base_color: Color::BLACK,
        unlit: true,
        depth_bias: 20.0,
        ..default()
    });

    let mut generator = MeshGenerator::new(FONT_BYTES);
    let text_scale = Mat4::from_scale(Vec3::new(0.025, 0.025, 0.0001));
    let raw: MeshText = generator
        .generate_section(&spec.number.to_string(), false, Some(&text_scale.to_cols_array()))
        .expect("ball number mesh");
    let positions: Vec<[f32; 3]> = raw.vertices.chunks(3).map(|c| [c[0], c[1], c[2]]).collect();
    let (mut min_x, mut max_x) = (f32::MAX, f32::MIN);
    let (mut min_y, mut max_y) = (f32::MAX, f32::MIN);
    for p in &positions {
        min_x = min_x.min(p[0]);
        max_x = max_x.max(p[0]);
        min_y = min_y.min(p[1]);
        max_y = max_y.max(p[1]);
    }
    let center_offset = Vec3::new(-(min_x + max_x) * 0.5, -(min_y + max_y) * 0.5, 0.0);
    let uvs = vec![[0.0_f32, 0.0_f32]; positions.len()];
    let mut text_mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    );
    text_mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    text_mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    text_mesh.compute_flat_normals();
    let text_mesh_handle = meshes.add(text_mesh);

    commands
        .spawn((TacticBallEntity, PoolBalls(spec.number)))
        .insert(MaterialMeshBundle {
            mesh: meshes.add(Sphere::new(STANDARD_BALL_RADIUS)),
            material: materials.add(StandardMaterial {
                base_color: ball_color(spec.number as usize),
                perceptual_roughness: 0.14,
                reflectance: 0.55,
                metallic: 0.0,
                ..default()
            }),
            transform: Transform::from_translation(pos),
            ..default()
        })
        .insert(RigidBody::Dynamic)
        .insert(Collider::ball(STANDARD_BALL_RADIUS))
        .insert(BALL_RESTITUTION)
        .insert(ColliderMassProperties::Mass(BALL_MASS))
        .insert(BALL_DAMPING)
        .insert(Friction::coefficient(BALL_FRICTION_COEFF))
        .insert(DEFAULT_VELOCITY)
        .insert(ball_groups)
        .insert(Ccd::enabled())
        .insert(ActiveEvents::COLLISION_EVENTS)
        .with_children(|parent| {
            for (z_sign, rot) in [
                (1.0_f32, Quat::IDENTITY),
                (-1.0_f32, Quat::from_rotation_y(std::f32::consts::PI)),
            ] {
                parent
                    .spawn(MaterialMeshBundle {
                        mesh: circle_mesh.clone(),
                        material: circle_mat.clone(),
                        transform: Transform::from_translation(Vec3::new(
                            0.0,
                            0.0,
                            z_sign * STANDARD_BALL_RADIUS,
                        ))
                        .with_rotation(rot),
                        ..default()
                    })
                    .with_children(|decal| {
                        decal.spawn(MaterialMeshBundle {
                            mesh: text_mesh_handle.clone(),
                            material: text_mat.clone(),
                            transform: Transform::from_translation(
                                center_offset + Vec3::new(0.0, 0.0, 0.0002),
                            ),
                            ..default()
                        });
                    });
            }
        });
}

fn load_payload_into_world(
    payload: TacticPayload,
    commands: &mut Commands,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
    existing_balls: &Query<Entity, With<TacticBallEntity>>,
    session: &mut TacticSession,
    spin: &mut SpinSelection,
    banner: &mut TacticBannerState,
) {
    for e in existing_balls.iter() {
        commands.entity(e).despawn_recursive();
    }

    let mut has_cue = false;
    let mut lowest = 10u32;
    for spec in &payload.balls {
        if spec.is_cue {
            if !payload.cue_ball_in_hand {
                spawn_cue_ball(
                    commands,
                    meshes,
                    materials,
                    Vec3::new(spec.x, CUE_BALL_RADIUS, spec.z),
                );
                has_cue = true;
            }
        } else {
            lowest = lowest.min(spec.number);
            spawn_object_ball(commands, meshes, materials, spec);
        }
    }

    spin.reset();
    session.shots_taken = 0;
    session.elapsed_secs = 0.0;
    session.shot_motion_elapsed = 0.0;
    session.hud_bridge_accum = 1.0;
    session.first_contact_made = false;
    session.illegal_first_contact = false;
    session.cue_scratched = false;
    session.shot_log.clear();
    session.object_balls_at_shot_start.clear();
    session.lowest_ball_at_shot_start = lowest;
    session.time_remaining_secs = match payload.mode {
        TacticMode::TimeRunout => Some(payload.time_limit_secs.unwrap_or(60.0)),
        _ => None,
    };
    session.phase = if payload.cue_ball_in_hand || !has_cue {
        TacticPhase::BallInHand
    } else {
        TacticPhase::PreShot
    };

    let mode_sub = match payload.mode {
        TacticMode::OpenPlay => format!("Open Play • Rating {} • Target {lowest}-Ball", payload.rating),
        TacticMode::TimeRunout => format!(
            "Time Runout ({:.0}s) • Pocket a ball every turn • Target {lowest}-Ball",
            session.time_remaining_secs.unwrap_or(60.0)
        ),
        TacticMode::ShotRunout => format!(
            "Shot Runout • Par {} shots • Target {lowest}-Ball",
            payload.par_shots
        ),
    };
    banner.push(
        payload.title.to_uppercase(),
        mode_sub,
        Color::srgb(0.35, 0.82, 1.0),
        3.8,
    );
    session.active_payload = Some(payload);
}

fn poll_tactic_commands(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    existing_balls: Query<Entity, With<TacticBallEntity>>,
    mut session: ResMut<TacticSession>,
    mut spin: ResMut<SpinSelection>,
    mut banner: ResMut<TacticBannerState>,
) {
    let cmd = TACTIC_CMD_QUEUE.lock().ok().and_then(|mut q| q.pop_front());
    let Some(cmd) = cmd else { return };

    match cmd {
        TacticCommand::Load(payload) => {
            load_payload_into_world(
                payload,
                &mut commands,
                &mut meshes,
                &mut materials,
                &existing_balls,
                &mut session,
                &mut spin,
                &mut banner,
            );
        }
        TacticCommand::Reset => {
            if let Some(payload) = session.active_payload.clone() {
                load_payload_into_world(
                    payload,
                    &mut commands,
                    &mut meshes,
                    &mut materials,
                    &existing_balls,
                    &mut session,
                    &mut spin,
                    &mut banner,
                );
            }
        }
    }
}

fn emit_finish(
    session: &mut TacticSession,
    banner: &mut TacticBannerState,
    solved: bool,
    fail_reason: Option<&str>,
) {
    if session.phase == TacticPhase::Finished {
        return;
    }
    session.phase = TacticPhase::Finished;

    let Some(payload) = session.active_payload.as_ref() else {
        return;
    };

    if solved {
        banner.push(
            "TACTIC SOLVED!",
            format!(
                "Cleared in {} shot{} ({:.1}s)",
                session.shots_taken,
                if session.shots_taken == 1 { "" } else { "s" },
                session.elapsed_secs
            ),
            Color::srgb(0.30, 0.90, 0.54),
            6.0,
        );
    } else {
        let reason_text = match fail_reason {
            Some("scratch") => "Cue ball pocketed (scratch)",
            Some("illegal_contact") => "Illegal first contact — hit the lowest ball first",
            Some("no_pocket") => "Turn ended with no ball pocketed",
            Some("out_of_shots") => "Shot budget exhausted",
            Some("timeout") => "Time expired",
            _ => "Tactic failed",
        };
        banner.push(
            "TACTIC FAILED",
            reason_text,
            Color::srgb(0.96, 0.34, 0.34),
            6.0,
        );
    }

    let result = TacticResult {
        tactic_id: payload.tactic_id.clone(),
        mode: payload.mode,
        solved,
        fail_reason: fail_reason.map(str::to_string),
        shots_taken: session.shots_taken,
        elapsed_ms: (session.elapsed_secs * 1000.0).round() as u32,
        shot_log: session.shot_log.clone(),
    };
    if let Ok(json) = serde_json::to_string(&result) {
        let _ = js_on_tactic_finished(&json);
    }
}

fn tick_tactic_timers_and_hud(
    time: Res<Time>,
    mut session: ResMut<TacticSession>,
    mut banner: ResMut<TacticBannerState>,
    pool_q: Query<&PoolBalls>,
    mut banner_q: Query<(&mut BackgroundColor, &mut BorderColor), With<TacticBannerRoot>>,
    mut headline_q: Query<
        &mut Text,
        (
            With<TacticHeadlineText>,
            Without<TacticSubtitleText>,
            Without<TacticStatusText>,
            Without<SpinLabelText>,
        ),
    >,
    mut subtitle_q: Query<
        &mut Text,
        (
            With<TacticSubtitleText>,
            Without<TacticHeadlineText>,
            Without<TacticStatusText>,
            Without<SpinLabelText>,
        ),
    >,
    mut status_q: Query<
        &mut Text,
        (
            With<TacticStatusText>,
            Without<TacticHeadlineText>,
            Without<TacticSubtitleText>,
            Without<SpinLabelText>,
        ),
    >,
) {
    let dt = time.delta_seconds();
    banner.elapsed += dt;

    if matches!(
        session.phase,
        TacticPhase::BallInHand | TacticPhase::PreShot | TacticPhase::InMotion
    ) {
        session.elapsed_secs += dt;
        if let Some(ref mut rem) = session.time_remaining_secs {
            *rem = (*rem - dt).max(0.0);
            if *rem <= 0.0 {
                emit_finish(&mut session, &mut banner, false, Some("timeout"));
            }
        }
    }

    // Apply banner alpha
    let alpha = banner.alpha();
    if let Ok((mut bg, mut border)) = banner_q.get_single_mut() {
        bg.0 = Color::srgba(0.06, 0.09, 0.14, 0.84 * alpha);
        let acc = banner.accent.to_srgba();
        border.0 = Color::srgba(acc.red, acc.green, acc.blue, 0.80 * alpha);
    }
    if let Ok(mut text) = headline_q.get_single_mut() {
        let acc = banner.accent.to_srgba();
        text.sections[0].value = banner.headline.clone();
        text.sections[0].style.color = Color::srgba(
            0.65 + 0.35 * acc.red,
            0.65 + 0.35 * acc.green,
            0.65 + 0.35 * acc.blue,
            alpha,
        );
    }
    if let Ok(mut text) = subtitle_q.get_single_mut() {
        text.sections[0].value = banner.subtitle.clone();
        text.sections[0].style.color = Color::srgba(0.84, 0.90, 0.97, 0.95 * alpha);
    }

    let lowest = pool_q.iter().map(|b| b.0).min().unwrap_or(9);

    // Status pill & throttled JS HUD updates (~10 Hz)
    if let Some(payload) = session.active_payload.as_ref() {
        let shots_left = match payload.mode {
            TacticMode::ShotRunout => payload.par_shots as i32 - session.shots_taken as i32,
            _ => -1,
        };
        let time_ms = session
            .time_remaining_secs
            .map(|s| (s * 1000.0).round() as i32)
            .unwrap_or(-1);

        if let Ok(mut st) = status_q.get_single_mut() {
            let mode_info = match payload.mode {
                TacticMode::OpenPlay => format!("Shots: {}", session.shots_taken),
                TacticMode::TimeRunout => format!(
                    "Time: {:.1}s  |  Shots: {}",
                    session.time_remaining_secs.unwrap_or(0.0),
                    session.shots_taken
                ),
                TacticMode::ShotRunout => {
                    format!("Shots: {}/{}", session.shots_taken, payload.par_shots)
                }
            };
            let action = match session.phase {
                TacticPhase::BallInHand => "Place Cue Ball (A)",
                TacticPhase::PreShot => "Aim & SPACE to Shoot",
                TacticPhase::InMotion => "Rolling...",
                TacticPhase::Finished => "Complete",
                TacticPhase::Waiting => "Waiting...",
            };
            st.sections[0].value = format!(
                "Rating {}  |  Target: {}-Ball  |  {}  |  {}",
                payload.rating, lowest, mode_info, action
            );
        }

        session.hud_bridge_accum += dt;
        if session.hud_bridge_accum >= 0.10 {
            session.hud_bridge_accum = 0.0;
            let _ = js_on_tactic_hud_update(session.shots_taken, shots_left, time_ms, lowest);
        }
    }
}

// --- Ball-in-Hand Placement ---
fn tactics_ball_in_hand(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut gizmos: Gizmos,
    mut session: ResMut<TacticSession>,
    spin: Res<SpinSelection>,
    keys: Res<ButtonInput<KeyCode>>,
    mouse: Res<ButtonInput<MouseButton>>,
    camera_q: Query<(&Camera, &GlobalTransform), With<MyGameCamera>>,
    window_q: Query<&Window, With<PrimaryWindow>>,
    pool_q: Query<&Transform, With<PoolBalls>>,
) {
    if session.phase != TacticPhase::BallInHand || spin.pointer_captured {
        return;
    }
    let Ok((cam, cam_tf)) = camera_q.get_single() else {
        return;
    };
    let Ok(window) = window_q.get_single() else {
        return;
    };
    let Ok(cursor) = get_vec3_of_local_cursor_position_from_global(cam, cam_tf, window) else {
        return;
    };

    let max_x = TABLE_WIDTH - 0.02 - CUE_BALL_RADIUS - 0.005;
    let max_z = TABLE_LENGTH - 0.02 - CUE_BALL_RADIUS - 0.005;
    let clamped = Vec3::new(
        cursor.x.clamp(-max_x, max_x),
        CUE_BALL_RADIUS,
        cursor.z.clamp(-max_z, max_z),
    );

    let min_sep = CUE_BALL_RADIUS + STANDARD_BALL_RADIUS + 0.006;
    let valid = pool_q
        .iter()
        .all(|t| Vec2::new(t.translation.x - clamped.x, t.translation.z - clamped.z).length() >= min_sep);

    let ring_color = if valid {
        Color::srgb(0.35, 0.95, 0.55)
    } else {
        Color::srgb(0.95, 0.30, 0.30)
    };
    gizmos.circle(
        Vec3::new(clamped.x, 0.015, clamped.z),
        Dir3::Y,
        CUE_BALL_RADIUS * 1.15,
        ring_color,
    );

    if valid && (keys.just_pressed(KeyCode::KeyA) || mouse.just_pressed(MouseButton::Left)) {
        spawn_cue_ball(&mut commands, &mut meshes, &mut materials, clamped);
        session.phase = TacticPhase::PreShot;
    }
}

// --- Aiming, Gizmo Trajectory Preview & Shot Execution ---
fn tactics_aim_and_shoot(
    mut commands: Commands,
    mut gizmos: Gizmos,
    mut session: ResMut<TacticSession>,
    mut spin: ResMut<SpinSelection>,
    shot_power_q: Query<&ShotPower>,
    cue_q: Query<(Entity, &Transform), With<CueBall>>,
    pool_q: Query<(Entity, &Transform, &PoolBalls)>,
    rapier_context: Res<RapierContext>,
    keys: Res<ButtonInput<KeyCode>>,
    camera_q: Query<(&Camera, &GlobalTransform), With<MyGameCamera>>,
    window_q: Query<&Window, With<PrimaryWindow>>,
) {
    if session.phase != TacticPhase::PreShot || spin.pointer_captured {
        return;
    }
    let Ok((cue_entity, cue_tf)) = cue_q.get_single() else {
        return;
    };
    let Ok(shot_power) = shot_power_q.get_single() else {
        return;
    };
    let Ok((cam, cam_tf)) = camera_q.get_single() else {
        return;
    };
    let Ok(window) = window_q.get_single() else {
        return;
    };
    let Ok(local_cursor) = get_vec3_of_local_cursor_position_from_global(cam, cam_tf, window)
    else {
        return;
    };

    let mut aim_vec = Vec3::new(local_cursor.x, STANDARD_BALL_RADIUS, local_cursor.z)
        - cue_tf.translation;
    aim_vec.y = 0.0;
    let aim_dir = aim_vec.normalize_or_zero();
    if aim_dir.length_squared() < 1e-6 {
        return;
    }

    // Power pull-back indicator behind the cue ball
    let power_len = (shot_power.0 - 1.8).max(0.05) * 0.22;
    let power_t = ((shot_power.0 - 2.0) / 2.5).clamp(0.0, 1.0);
    let power_color = Color::srgb(0.25 + 0.75 * power_t, 0.92 - 0.65 * power_t, 0.25);
    gizmos.line(
        cue_tf.translation,
        cue_tf.translation - aim_dir * power_len,
        power_color,
    );

    // Shape-cast only against GROUP_1 (object balls & rails), completely ignoring GROUP_2 floor
    let filter = QueryFilter::new()
        .groups(CollisionGroups::new(Group::GROUP_1, Group::GROUP_1))
        .exclude_rigid_body(cue_entity)
        .exclude_sensors();

    if let Some((hit_entity, shape_hit)) = rapier_context.cast_shape(
        cue_tf.translation,
        Quat::IDENTITY,
        aim_dir,
        &Collider::ball(CUE_BALL_RADIUS),
        ShapeCastOptions {
            max_time_of_impact: 3.5,
            target_distance: 0.0,
            stop_at_penetration: false,
            compute_impact_geometry_on_penetration: false,
        },
        filter,
    ) {
        let ghost_center = cue_tf.translation + aim_dir * shape_hit.time_of_impact;
        gizmos.line(cue_tf.translation, ghost_center, Color::srgba(1.0, 1.0, 1.0, 0.92));
        gizmos.circle(
            Vec3::new(ghost_center.x, STANDARD_BALL_RADIUS, ghost_center.z),
            Dir3::Y,
            CUE_BALL_RADIUS,
            Color::srgba(1.0, 1.0, 1.0, 0.55),
        );

        if let Some(details) = shape_hit.details {
            if let Ok((_, obj_tf, _)) = pool_q.get(hit_entity) {
                let mut obj_dir = details.normal2;
                obj_dir.y = 0.0;
                let obj_dir = obj_dir.normalize_or_zero();
                let tangent = (aim_dir - aim_dir.dot(obj_dir) * obj_dir).normalize_or_zero();

                gizmos.line(
                    obj_tf.translation,
                    obj_tf.translation + obj_dir * 0.75,
                    Color::srgb(1.0, 0.85, 0.25),
                );
                gizmos.line(
                    ghost_center,
                    ghost_center + tangent * 0.45,
                    Color::srgba(0.45, 0.82, 1.0, 0.85),
                );
            }
        }
    } else {
        gizmos.line(
            cue_tf.translation,
            cue_tf.translation + aim_dir * 1.4,
            Color::srgba(1.0, 1.0, 1.0, 0.75),
        );
    }

    if keys.just_pressed(KeyCode::Space) {
        let power = shot_power.0 * 1.25;
        let angvel = compute_shot_angvel(aim_dir, power, spin.offset).clamp_length_max(350.0);

        let obj_set: HashSet<u32> = pool_q.iter().map(|(_, _, b)| b.0).collect();
        session.lowest_ball_at_shot_start = obj_set.iter().copied().min().unwrap_or(9);
        session.object_balls_at_shot_start = obj_set;
        session.first_contact_made = false;
        session.illegal_first_contact = false;
        session.cue_scratched = false;
        session.shot_motion_elapsed = 0.0;
        session.shots_taken += 1;
        session.shot_log.push(ShotRecord {
            power,
            dir: [aim_dir.x, aim_dir.z],
            angvel: [angvel.x, angvel.y, angvel.z],
        });

        commands.entity(cue_entity).insert(Velocity {
            linvel: aim_dir * power,
            angvel,
        });
        spin.reset();
        session.phase = TacticPhase::InMotion;
    }
}

fn update_target_torus(
    session: Res<TacticSession>,
    mut torus_q: Query<(&mut Transform, &mut Visibility), (With<TargetBallTorus>, Without<PoolBalls>)>,
    pool_q: Query<(&PoolBalls, &Transform), Without<TargetBallTorus>>,
) {
    let show = matches!(session.phase, TacticPhase::BallInHand | TacticPhase::PreShot);
    let lowest = pool_q.iter().map(|(b, _)| b.0).min();
    let target_pos = lowest.and_then(|num| {
        pool_q
            .iter()
            .find(|(b, _)| b.0 == num)
            .map(|(_, tf)| tf.translation)
    });

    for (mut torus_tf, mut vis) in &mut torus_q {
        if let (true, Some(pos)) = (show, target_pos) {
            torus_tf.translation = pos;
            *vis = Visibility::Visible;
        } else {
            *vis = Visibility::Hidden;
        }
    }
}

fn despawn_pocketed_tactic_balls(
    mut commands: Commands,
    mut session: ResMut<TacticSession>,
    cue_q: Query<(Entity, &Transform), With<CueBall>>,
    pool_q: Query<(Entity, &Transform), With<PoolBalls>>,
) {
    if session.phase != TacticPhase::InMotion {
        return;
    }
    if let Ok((cue_e, cue_tf)) = cue_q.get_single() {
        if cue_tf.translation.y < -0.35 {
            session.cue_scratched = true;
            commands.entity(cue_e).despawn_recursive();
        }
    }
    for (e, tf) in &pool_q {
        if tf.translation.y < -0.35 {
            commands.entity(e).despawn_recursive();
        }
    }
}

fn detect_first_contact(
    mut collision_events: EventReader<CollisionEvent>,
    mut session: ResMut<TacticSession>,
    cue_q: Query<Entity, With<CueBall>>,
    pool_q: Query<&PoolBalls>,
) {
    if session.phase != TacticPhase::InMotion || session.first_contact_made {
        collision_events.clear();
        return;
    }
    let Ok(cue_e) = cue_q.get_single() else {
        collision_events.clear();
        return;
    };

    for event in collision_events.read() {
        if let CollisionEvent::Started(e1, e2, _) = *event {
            let other = if e1 == cue_e {
                e2
            } else if e2 == cue_e {
                e1
            } else {
                continue;
            };
            if let Ok(ball) = pool_q.get(other) {
                session.first_contact_made = true;
                if ball.0 != session.lowest_ball_at_shot_start {
                    session.illegal_first_contact = true;
                }
                break;
            }
        }
    }
}

/// Runs in `Last` schedule (after Rapier `PostUpdate` simulation) to avoid premature stop detection.
fn evaluate_shot_completion(
    time: Res<Time>,
    mut session: ResMut<TacticSession>,
    mut banner: ResMut<TacticBannerState>,
    cue_vel_q: Query<&Velocity, With<CueBall>>,
    pool_q: Query<(&Velocity, &PoolBalls)>,
) {
    if session.phase != TacticPhase::InMotion {
        return;
    }

    session.shot_motion_elapsed += time.delta_seconds();
    if session.shot_motion_elapsed < MIN_SHOT_MOTION_SECS {
        return;
    }

    for v in &cue_vel_q {
        if v.linvel.length_squared() > EPS * EPS || v.angvel.length_squared() > EPS * EPS {
            return;
        }
    }
    for (v, _) in &pool_q {
        if v.linvel.length_squared() > EPS * EPS || v.angvel.length_squared() > EPS * EPS {
            return;
        }
    }

    // All balls have settled — enforce 9-ball & mode-specific rules
    let remaining_objects: HashSet<u32> = pool_q.iter().map(|(_, b)| b.0).collect();
    let pocketed_count = session
        .object_balls_at_shot_start
        .difference(&remaining_objects)
        .count();
    let nine_pocketed = !remaining_objects.contains(&9);

    if session.cue_scratched || cue_vel_q.get_single().is_err() {
        emit_finish(&mut session, &mut banner, false, Some("scratch"));
        return;
    }
    if !session.first_contact_made || session.illegal_first_contact {
        emit_finish(&mut session, &mut banner, false, Some("illegal_contact"));
        return;
    }
    if nine_pocketed {
        emit_finish(&mut session, &mut banner, true, None);
        return;
    }

    let Some(payload) = session.active_payload.clone() else {
        return;
    };

    match payload.mode {
        TacticMode::TimeRunout => {
            if pocketed_count == 0 {
                emit_finish(&mut session, &mut banner, false, Some("no_pocket"));
                return;
            }
        }
        TacticMode::ShotRunout => {
            if session.shots_taken >= payload.par_shots {
                emit_finish(&mut session, &mut banner, false, Some("out_of_shots"));
                return;
            }
        }
        TacticMode::OpenPlay => {
            if payload.fail_on_no_pocket && pocketed_count == 0 {
                emit_finish(&mut session, &mut banner, false, Some("no_pocket"));
                return;
            }
        }
    }

    // Rack continues
    let next_lowest = remaining_objects.iter().copied().min().unwrap_or(9);
    if pocketed_count > 0 {
        banner.push(
            "NICE SHOT!",
            format!("Next target: {next_lowest}-Ball"),
            Color::srgb(0.32, 0.88, 0.56),
            2.0,
        );
    }
    session.phase = TacticPhase::PreShot;
}
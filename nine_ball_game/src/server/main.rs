use axum::{
    extract::ws::{Message, WebSocket, WebSocketUpgrade},
    response::IntoResponse,
    routing::any,
    Router,
};
use bevy::app::ScheduleRunnerPlugin;
use bevy::prelude::{Res, State};
use bevy::state::app::StatesPlugin;
use bevy::{prelude::*, scene::ScenePlugin};
use bevy_rapier3d::prelude::*;
use clap::Parser;
use futures_util::{SinkExt, StreamExt};
use nine_ball_game::{
    BallData, ClientMessage, GamePhase, GameState, WhoseMove, BALL_FRICTION_COEFF,
    CUE_BALL_RADIUS, FRICTION_COEFF, STANDARD_BALL_RADIUS, TABLE_FRICTION_COEFF, TABLE_LENGTH,
    TABLE_WIDTH,
};
use rand::seq::SliceRandom;
use rand::Rng;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc};

// --- 1. DEFINE RESOURCES ---

#[derive(Resource)]
pub struct BrowserInbound(pub mpsc::UnboundedReceiver<Vec<u8>>);

#[derive(Resource)]
pub struct BrowserOutbound(pub broadcast::Sender<Vec<u8>>);

#[derive(Resource)]
pub struct GameTokens {
    pub p1: String,
    pub p2: String,
    pub match_id: String,
}

// --- 2. CLI ARGUMENTS ---
#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    #[arg(long, default_value_t = 8000)]
    port: u16,

    #[arg(long, default_value = "")]
    p1_token: String,

    #[arg(long, default_value = "")]
    p2_token: String,

    #[arg(long, default_value = "")]
    match_id: String,
}

// --- 3. MAIN ENTRY POINT ---
fn main() {
    let args = Args::parse();
    println!(
        "Server starting on port {} | P1: {} | P2: {} | match_id: {}",
        args.port, args.p1_token, args.p2_token, args.match_id
    );

    // -- A. Setup Channels --

    // 1. INBOUND (Clients -> Bevy): Standard MPSC (Many inputs, one consumer)
    let (tx_to_bevy, rx_to_bevy) = mpsc::unbounded_channel();

    // 2. OUTBOUND (Bevy -> Clients): BROADCAST (One producer, many listeners)
    // Capacity 100 prevents laggy clients from crashing the server
    let (tx_from_bevy, _) = broadcast::channel::<Vec<u8>>(100);

    // -- B. Start WebSocket Server --
    let port = args.port;
    let tx_to_bevy_clone = tx_to_bevy.clone();
    let tx_from_bevy_clone = tx_from_bevy.clone();

    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            start_network_listener(port, tx_to_bevy_clone, tx_from_bevy_clone).await;
        });
    });

    // -- C. Setup Bevy App --
    let mut app = App::new();

    app.add_plugins(
        MinimalPlugins.set(ScheduleRunnerPlugin::run_loop(Duration::from_secs_f64(
            1.0 / 60.0,
        ))),
    );

    app.add_plugins((
        AssetPlugin::default(),
        HierarchyPlugin::default(),
        TransformPlugin::default(),
        ScenePlugin::default(),
        bevy::log::LogPlugin::default(),
        StatesPlugin,
    ));

    app.init_asset::<Mesh>();
    app.init_asset::<Scene>();
    app.init_asset::<StandardMaterial>();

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
        });

    // Insert Resources
    app.insert_resource(BrowserInbound(rx_to_bevy));
    app.insert_resource(BrowserOutbound(tx_from_bevy));
    app.insert_resource(GameTokens {
        p1: args.p1_token,
        p2: args.p2_token,
        match_id: args.match_id,
    });

    app.insert_state(WhoseMove::Player1)
        .insert_state(GamePhase::PreShot);
    app.add_systems(Update, broadcast_state_to_clients)
        .add_systems(Update, handle_incoming_network_messages);

    app.insert_resource(GameState::default());
    app.add_systems(Update, update_gamestate);
    app.add_plugins(NineBallRuleset);

    app.run();
}

fn broadcast_state_to_clients(
    game_state: Res<GameState>,
    network_out: Res<BrowserOutbound>,
) {
    match bincode::serialize(&*game_state) {
        Ok(data) => {
            let _ = network_out.0.send(data);
        }
        Err(e) => {
            eprintln!("Failed to serialize GameState: {}", e);
        }
    }
}

fn update_gamestate(
    mut gamestate: ResMut<GameState>,
    pool_ball_query: Query<(&Transform, &Velocity, &PoolBalls)>,
    cue_ball_query: Query<(&Transform, &Velocity), With<CueBall>>,
    gamephase_res: Res<State<GamePhase>>,
    whose_move_res: Res<State<WhoseMove>>,
) {
    let mut ball_vec = vec![];

    // 1. Collect Normal Balls
    for (t, v, p) in pool_ball_query.iter() {
        ball_vec.push(BallData {
            number: p.0,
            position: t.translation,
            velocity: v.linvel,
            rotation: t.rotation,
            is_cue: false,
        });
    }

    // 2. Collect Cue Ball
    if let Ok((t, v)) = cue_ball_query.get_single() {
        ball_vec.push(BallData {
            number: 0,
            position: t.translation,
            velocity: v.linvel,
            rotation: t.rotation,
            is_cue: true,
        });
    }

    gamestate.whose_move = whose_move_res.get().clone();
    gamestate.phase = gamephase_res.get().clone();
    gamestate.should_show_shot_controls = true;
    gamestate.balls = ball_vec;
}

fn handle_incoming_network_messages(
    mut inbound: ResMut<BrowserInbound>,
    mut shot_events: EventWriter<ShotMade>,
    current_state: Res<State<GamePhase>>,
    mut set_state: ResMut<NextState<GamePhase>>,
    mut commands: Commands,
    mut cue_ball_query: Query<Entity, With<CueBall>>,
    game_tokens: Res<GameTokens>,
    whose_move: Res<State<WhoseMove>>,
) {
    while let Ok(bytes) = inbound.0.try_recv() {
        match bincode::deserialize::<ClientMessage>(&bytes) {
            Ok(message) => {
                println!("Server received: {:?}", message);

                match message {
                    ClientMessage::Shot {
                        power,
                        direction,
                        angvel,
                        token,
                    } => {
                        if !match **whose_move {
                            WhoseMove::Player1 => {
                                game_tokens.p1 == token
                                    && **whose_move == WhoseMove::Player1
                                    && **current_state == GamePhase::PreShot
                            }
                            WhoseMove::Player2 => {
                                game_tokens.p2 == token
                                    && **whose_move == WhoseMove::Player2
                                    && **current_state == GamePhase::PreShot
                            }
                        } {
                            println!("Shot Rejected: Auth token does not match or not players turn");
                            return;
                        }

                        println!("Processing shot: Power {}", power);
                        if let Ok(cue_ball) = cue_ball_query.get_single_mut() {
                            let clamped_angvel = angvel.clamp_length_max(350.0);
                            commands.entity(cue_ball).insert(Velocity {
                                linvel: direction * power,
                                angvel: clamped_angvel,
                            });
                            shot_events.send(ShotMade);
                        }
                    }
                    ClientMessage::BallPlacement { position, token } => {
                        if !match **whose_move {
                            WhoseMove::Player1 => {
                                game_tokens.p1 == token
                                    && **whose_move == WhoseMove::Player1
                                    && **current_state == GamePhase::BallInHand
                            }
                            WhoseMove::Player2 => {
                                game_tokens.p2 == token
                                    && **whose_move == WhoseMove::Player2
                                    && **current_state == GamePhase::BallInHand
                            }
                        } {
                            println!(
                                "Ball Placement Rejected: Auth token does not match or not players turn"
                            );
                            return;
                        }

                        println!("Moving cue ball to: {}", position);

                        if let Ok(cue_ball) = cue_ball_query.get_single_mut() {
                            commands
                                .entity(cue_ball)
                                .insert(TransformBundle::from(Transform::from_translation(
                                    position + Vec3::Y * 2.0,
                                )))
                                .insert(Velocity {
                                    linvel: Vec3::ZERO,
                                    angvel: Vec3::ZERO,
                                });
                        } else {
                            commands
                                .spawn(RigidBody::Dynamic)
                                .insert(Collider::ball(CUE_BALL_RADIUS))
                                .insert(BALL_RESTITUTION)
                                .insert(TransformBundle::from(Transform::from_translation(
                                    position + Vec3::Y * 2.0,
                                )))
                                .insert(ColliderMassProperties::Mass(BALL_MASS))
                                .insert(BALL_DAMPING)
                                .insert(Friction::coefficient(BALL_FRICTION_COEFF))
                                .insert(CueBall)
                                .insert(Ccd::enabled())
                                .insert(ActiveEvents::COLLISION_EVENTS)
                                .insert(Velocity {
                                    linvel: Vec3::ZERO,
                                    angvel: Vec3::ZERO,
                                });
                        }

                        set_state.set(GamePhase::PreShot);
                    }
                    _ => {}
                }
            }
            Err(e) => eprintln!("Failed to deserialize client message: {}", e),
        }
    }
}

// --- 4. NETWORK LOGIC ---
#[derive(Clone)]
struct NetworkState {
    to_bevy: mpsc::UnboundedSender<Vec<u8>>,
    from_bevy_broadcast: broadcast::Sender<Vec<u8>>,
}

async fn start_network_listener(
    port: u16,
    tx_to_bevy: mpsc::UnboundedSender<Vec<u8>>,
    tx_from_bevy: broadcast::Sender<Vec<u8>>,
) {
    let state = NetworkState {
        to_bevy: tx_to_bevy,
        from_bevy_broadcast: tx_from_bevy,
    };

    let app = Router::new().route("/", any(ws_handler)).with_state(state);

    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    println!("WebSocket Listener bound to {}", addr);

    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    axum::serve(listener, app).await.unwrap();
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    axum::extract::State(state): axum::extract::State<NetworkState>,
) -> impl IntoResponse {
    ws.on_upgrade(|socket| handle_socket(socket, state))
}

async fn handle_socket(socket: WebSocket, state: NetworkState) {
    let (mut sender, mut receiver) = socket.split();
    let mut my_rx = state.from_bevy_broadcast.subscribe();

    loop {
        tokio::select! {
            Some(msg) = receiver.next() => {
                match msg {
                    Ok(Message::Binary(data)) => {
                        let _ = state.to_bevy.send(data);
                    }
                    Ok(Message::Close(_)) => break,
                    _ => {}
                }
            }

            Ok(msg) = my_rx.recv() => {
                if sender.send(Message::Binary(msg)).await.is_err() {
                    break;
                }
            }
        }
    }
}

fn setup_physics_for_nine_ball(mut commands: Commands) {
    // Create the ground
    commands
        .spawn(RigidBody::Fixed)
        .insert(Collider::cuboid(TABLE_WIDTH, 0.0, TABLE_LENGTH))
        .insert(Friction::coefficient(TABLE_FRICTION_COEFF))
        .insert(TransformBundle::from(Transform::from_xyz(0.0, 0.0, 0.0)));

    commands
        .spawn(RigidBody::Fixed)
        .insert(Collider::cuboid(TABLE_WIDTH, 0.0, TABLE_LENGTH))
        .insert(Friction::coefficient(TABLE_FRICTION_COEFF))
        .insert(TransformBundle::from(Transform::from_xyz(0.0, 5.0, 0.0)));

    // Create the walls
    commands
        .spawn(RigidBody::Fixed)
        .insert(Collider::cuboid(
            WALL_DIMENSIONS.half_size.x,
            WALL_DIMENSIONS.half_size.y,
            WALL_DIMENSIONS.half_size.z,
        ))
        .insert(TransformBundle::from_transform(Transform::from_translation(
            Vec3::new(TABLE_WIDTH, 0.0, TABLE_WIDTH),
        )))
        .insert(Restitution {
            coefficient: 1.0,
            combine_rule: CoefficientCombineRule::Max,
        });

    commands
        .spawn(RigidBody::Fixed)
        .insert(Collider::cuboid(
            WALL_DIMENSIONS.half_size.x,
            WALL_DIMENSIONS.half_size.y,
            WALL_DIMENSIONS.half_size.z,
        ))
        .insert(TransformBundle::from_transform(Transform::from_translation(
            Vec3::new(TABLE_WIDTH, 0.0, -TABLE_WIDTH),
        )))
        .insert(Friction::coefficient(FRICTION_COEFF))
        .insert(Restitution {
            coefficient: 1.0,
            combine_rule: CoefficientCombineRule::Max,
        });

    commands
        .spawn(RigidBody::Fixed)
        .insert(Collider::cuboid(
            WALL_DIMENSIONS.half_size.x,
            WALL_DIMENSIONS.half_size.y,
            WALL_DIMENSIONS.half_size.z,
        ))
        .insert(TransformBundle::from_transform(Transform::from_translation(
            Vec3::new(-TABLE_WIDTH, 0.0, TABLE_WIDTH),
        )))
        .insert(Restitution {
            coefficient: 1.0,
            combine_rule: CoefficientCombineRule::Max,
        });

    commands
        .spawn(RigidBody::Fixed)
        .insert(Collider::cuboid(
            WALL_DIMENSIONS.half_size.x,
            WALL_DIMENSIONS.half_size.y,
            WALL_DIMENSIONS.half_size.z,
        ))
        .insert(TransformBundle::from_transform(Transform::from_translation(
            Vec3::new(-TABLE_WIDTH, 0.0, -TABLE_WIDTH),
        )))
        .insert(Restitution {
            coefficient: 1.0,
            combine_rule: CoefficientCombineRule::Max,
        });

    commands
        .spawn(RigidBody::Fixed)
        .insert(Collider::cuboid(
            WALL_DIMENSIONS.half_size.z,
            WALL_DIMENSIONS.half_size.y,
            WALL_DIMENSIONS.half_size.x,
        ))
        .insert(TransformBundle::from_transform(Transform::from_translation(
            Vec3::new(0.0, 0.0, -TABLE_LENGTH),
        )))
        .insert(Restitution {
            coefficient: 1.0,
            combine_rule: CoefficientCombineRule::Max,
        });

    commands
        .spawn(RigidBody::Fixed)
        .insert(Collider::cuboid(
            WALL_DIMENSIONS.half_size.z,
            WALL_DIMENSIONS.half_size.y,
            WALL_DIMENSIONS.half_size.x,
        ))
        .insert(TransformBundle::from_transform(Transform::from_translation(
            Vec3::new(0.0, 0.0, TABLE_LENGTH),
        )))
        .insert(Restitution {
            coefficient: 1.0,
            combine_rule: CoefficientCombineRule::Max,
        });

    // Create the cue ball
    commands
        .spawn(RigidBody::Dynamic)
        .insert(Collider::ball(CUE_BALL_RADIUS))
        .insert(BALL_RESTITUTION)
        .insert(TransformBundle::from(Transform::from_xyz(
            0.0,
            CUE_BALL_RADIUS,
            -TABLE_WIDTH,
        )))
        .insert(ColliderMassProperties::Mass(BALL_MASS))
        .insert(BALL_DAMPING)
        .insert(Friction::coefficient(BALL_FRICTION_COEFF))
        .insert(DEFAULT_VELOCITY)
        .insert(CueBall)
        .insert(Ccd::enabled())
        .insert(ActiveEvents::COLLISION_EVENTS);

    // Rack geometry
    let r = STANDARD_BALL_RADIUS;
    const SPACING_EPSILON: f32 = 0.0005;
    const MAX_JITTER: f32 = 0.0002;

    let spacing_r = r + SPACING_EPSILON;
    let z_spacing = 3.0_f32.sqrt() * spacing_r;
    let x_spacing = spacing_r;
    let center_z = TABLE_WIDTH;

    let rack_positions = vec![
        // Row 1 (Apex - 1-ball)
        Vec3::new(0.0, r, center_z - 2.0 * z_spacing),
        // Row 2
        Vec3::new(-x_spacing, r, center_z - z_spacing),
        Vec3::new(x_spacing, r, center_z - z_spacing),
        // Row 3 (Wing Row - Center is 9-ball spot)
        Vec3::new(-2.0 * x_spacing, r, center_z),
        Vec3::new(0.0, r, center_z),
        Vec3::new(2.0 * x_spacing, r, center_z),
        // Row 4
        Vec3::new(-x_spacing, r, center_z + z_spacing),
        Vec3::new(x_spacing, r, center_z + z_spacing),
        // Row 5 (Bottom Tip)
        Vec3::new(0.0, r, center_z + 2.0 * z_spacing),
    ];

    let mut spawn_list: Vec<(u32, Vec3)> = Vec::new();
    spawn_list.push((1, rack_positions[0]));
    spawn_list.push((9, rack_positions[4]));

    let mut other_balls = vec![2, 3, 4, 5, 6, 7, 8];
    let mut rng = rand::thread_rng();
    other_balls.shuffle(&mut rng);

    let available_indices = vec![1, 2, 3, 5, 6, 7, 8];
    for (i, &ball_num) in other_balls.iter().enumerate() {
        let target_index = available_indices[i];
        spawn_list.push((ball_num, rack_positions[target_index]));
    }

    for (ball_number, mut pos) in spawn_list {
        if ball_number != 9 {
            let x_jitter: f32 = rng.gen_range(-MAX_JITTER..MAX_JITTER);
            let z_jitter: f32 = rng.gen_range(-MAX_JITTER..MAX_JITTER);
            pos.x += x_jitter;
            pos.z += z_jitter;
        }

        commands
            .spawn(RigidBody::Dynamic)
            .insert(Collider::ball(STANDARD_BALL_RADIUS))
            .insert(BALL_RESTITUTION)
            .insert(PoolBalls(ball_number))
            .insert(ColliderMassProperties::Mass(BALL_MASS))
            .insert(BALL_DAMPING)
            .insert(DEFAULT_VELOCITY)
            .insert(Friction::coefficient(BALL_FRICTION_COEFF))
            .insert(TransformBundle::from(Transform::from_translation(pos)))
            .insert(Ccd::enabled())
            .insert(ActiveEvents::COLLISION_EVENTS);
    }
}

#[derive(Component, PartialEq, PartialOrd, Eq, Ord, Debug, Clone, Copy, Hash)]
struct PoolBalls(u32);

#[allow(dead_code)]
#[derive(Component)]
struct FloatingNumber(u32);

#[derive(Resource, Debug, Clone, PartialEq, Eq, Hash)]
struct PoolBallsOnTable(u32);

#[allow(dead_code)]
#[derive(Component)]
struct MainWindow;

#[allow(dead_code)]
#[derive(Component)]
struct SecondWindow;

#[derive(Component)]
struct CueBall;

#[allow(dead_code)]
#[derive(Component)]
struct Aimer;

#[allow(dead_code)]
#[derive(Component)]
struct SpinSelector;

#[allow(dead_code)]
#[derive(Component)]
struct MyGameCamera;

#[allow(dead_code)]
#[derive(Component)]
struct CurrentCuePosition;

#[allow(dead_code)]
#[derive(Component)]
struct ShotPower(f32, bool);

const BALL_MASS: f32 = 0.17;
const BALL_RESTITUTION: Restitution = Restitution::coefficient(1.00);
const DEFAULT_VELOCITY: Velocity = Velocity {
    linvel: Vec3::ZERO,
    angvel: Vec3::ZERO,
};
const BALL_DAMPING: Damping = Damping {
    linear_damping: 0.2533301,
    angular_damping: 0.253301,
};
const WALL_DIMENSIONS: Cuboid = Cuboid {
    half_size: Vec3::new(0.02, 120.55, 0.6096),
};
#[allow(dead_code)]
const WALL_MESH_DIMENSIONS: Cuboid = Cuboid {
    half_size: Vec3::new(0.02, 5.55, 0.6096),
};
#[allow(dead_code)]
const BACK_WALL_MESH_DIMENSIONS: Cuboid = Cuboid {
    half_size: Vec3::new(0.6096, 120.55, 0.002),
};
#[allow(dead_code)]
const TARGET_BALL_TORUS_DIMENSIONS: Torus = Torus {
    minor_radius: 0.002,
    major_radius: 0.06,
};
#[allow(dead_code)]
const CAMERA_HEIGHT: Vec3 = Vec3 {
    x: 0.0,
    y: 1.97,
    z: 0.0,
};

#[derive(Component, PartialEq, PartialOrd, Eq, Ord, Debug, Clone, Copy, Hash)]
struct TargetBallTorus;

fn query_target_ball_torus_in_nine_ball(
    mut commands: Commands,
    lowest_numbered_ball: Res<State<CorrectObjectBall>>,
    torus_query: Query<(Entity, &Transform), With<TargetBallTorus>>,
    pool_ball_query: Query<(&PoolBalls, &Transform)>,
) {
    let lowest_num = lowest_numbered_ball.0 .0;
    let toruses = torus_query.iter();
    for (ball, transform) in pool_ball_query.iter() {
        if ball.0 == lowest_num {
            for (torus, torus_transform) in toruses {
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

#[derive(States, Debug, Clone, PartialEq, Eq, Hash)]
struct CorrectObjectBall(PoolBalls);

pub struct GameMode;

impl Plugin for GameMode {
    fn build(&self, app: &mut App) {
        app.insert_state(GamePhase::PreShot)
            .insert_state(WhoseMove::Player1)
            .insert_state(Scratch(false))
            .insert_state(FirstContactHasBeenMade::NotYet)
            .add_systems(
                Update,
                despawn_pocketed_balls.run_if(in_state(GamePhase::InMotion)),
            )
            .add_event::<GameEndedEvent>()
            .add_event::<HumanPlayerMoveStart>()
            .add_event::<ComputerPlayerMoveStart>()
            .add_event::<ShotMade>()
            .add_event::<ShotCompletedPhysics>()
            .add_systems(Update, game_ended_event_reader)
            .add_systems(Update, send_game_ended_on_exit);
    }
}

fn should_check_object_ball(
    first_contact: Res<State<FirstContactHasBeenMade>>,
    phase: Res<State<GamePhase>>,
) -> bool {
    first_contact.get() == &FirstContactHasBeenMade::NotYet && phase.get() == &GamePhase::InMotion
}

pub struct NineBallRuleset;

impl Plugin for NineBallRuleset {
    fn build(&self, app: &mut App) {
        app.add_systems(Startup, setup_physics_for_nine_ball)
            .add_plugins(GameMode)
            .insert_state(CorrectObjectBall(PoolBalls(1)))
            .insert_resource(PoolBallsOnTable(9))
            .insert_state(Winner(WhoseMove::Player1))
            .add_systems(PostUpdate, state_setter_in_nine_ball_game)
            .add_systems(Update, query_target_ball_torus_in_nine_ball)
            .add_systems(
                Update,
                check_if_balls_still_rolling
                    .run_if(in_state(GamePhase::InMotion))
                    .after(PhysicsSet::StepSimulation),
            )
            .add_systems(OnEnter(GamePhase::PostShot), evaluate_shot_rules)
            .add_systems(
                Last,
                (
                    check_for_win_in_nine_ball,
                    set_correct_object_ball_after_shot_in_nine_ball,
                    tabulate_for_nine_ball,
                )
                    .run_if(in_state(GamePhase::PostShot))
                    .after(PhysicsSet::StepSimulation),
            )
            .add_systems(
                PostUpdate,
                check_for_correct_object_ball
                    .run_if(in_state(FirstContactHasBeenMade::NotYet))
                    .run_if(in_state(GamePhase::InMotion))
                    .run_if(should_check_object_ball)
                    .after(PhysicsSet::StepSimulation),
            )
            .add_systems(
                PostUpdate,
                clear_collision_events
                    .run_if(in_state(GamePhase::PostShot))
                    .after(PhysicsSet::StepSimulation),
            );
    }
}

fn clear_collision_events(mut collision_events: ResMut<Events<CollisionEvent>>) {
    collision_events.clear();
}

const EPS: f32 = 1e-2;

fn check_for_correct_object_ball(
    mut collision_events: EventReader<CollisionEvent>,
    previous_contact: Res<State<FirstContactHasBeenMade>>,
    mut next_first_contact_state: ResMut<NextState<FirstContactHasBeenMade>>,
    mut next_scratch_state: ResMut<NextState<Scratch>>,
    current_correct_object_ball: Res<State<CorrectObjectBall>>,
    cue_ball_query: Query<Entity, With<CueBall>>,
    pool_ball_query: Query<(Entity, &PoolBalls)>,
) {
    let Some(cue_ball_entity) = cue_ball_query.iter().next() else {
        return;
    };

    let correct_object_ball_number = current_correct_object_ball.0;

    for event in collision_events.read() {
        if let CollisionEvent::Started(e1, e2, _flags) = event {
            let (collider1, collider2) = (e1, e2);

            let (other_ball_entity, is_cue_ball_involved) = if collider1 == &cue_ball_entity {
                (collider2, true)
            } else if collider2 == &cue_ball_entity {
                (collider1, true)
            } else {
                continue;
            };

            if is_cue_ball_involved {
                if let Ok((_, other_pool_ball_component)) = pool_ball_query.get(*other_ball_entity)
                {
                    let collided_ball_number = other_pool_ball_component.0;
                    if previous_contact.get() == &FirstContactHasBeenMade::NotYet {
                        next_first_contact_state.set(FirstContactHasBeenMade::Yes);
                        println!(
                            "FIRST CONTACT HAS BEEN MADE with ball {}",
                            collided_ball_number
                        );

                        if collided_ball_number != correct_object_ball_number.0 {
                            println!(
                                "lowest numbered ball: {} first contact (incorrect) {:?}",
                                correct_object_ball_number.0, collided_ball_number
                            );
                            println!("scratch set by incorrect first contact");
                            next_scratch_state.set(Scratch(true));
                        } else {
                            println!(
                                "lowest numbered ball: {} first contact (correct) {}",
                                correct_object_ball_number.0, collided_ball_number
                            );
                        }
                    }
                }
            }
        }
    }
    collision_events.clear();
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
    println!("{:?}", lowest);
}

#[allow(dead_code)]
fn computer_ball_in_hand(
    mut commands: Commands,
    cue_ball_query: Query<Entity, With<CueBall>>,
    mut set_state: ResMut<NextState<GamePhase>>,
) {
    if let Ok(cue_ball_entity) = cue_ball_query.get_single() {
        commands.entity(cue_ball_entity).despawn();
    }

    commands
        .spawn(RigidBody::Dynamic)
        .insert(Collider::ball(CUE_BALL_RADIUS))
        .insert(BALL_RESTITUTION)
        .insert(TransformBundle::from(Transform::from_xyz(
            0.0,
            STANDARD_BALL_RADIUS,
            0.0,
        )))
        .insert(ColliderMassProperties::Mass(BALL_MASS))
        .insert(BALL_DAMPING)
        .insert(CueBall)
        .insert(Velocity {
            linvel: Vec3::ZERO,
            angvel: Vec3::ZERO,
        })
        .insert(Transform::from_translation(Vec3::new(
            0.0,
            CUE_BALL_RADIUS,
            0.0,
        )));
    set_state.set(GamePhase::PreShot);
}

fn despawn_pocketed_balls(
    mut commands: Commands,
    cue_ball_query: Query<(Entity, &Transform), With<CueBall>>,
    pool_ball_query: Query<(Entity, &Transform), With<PoolBalls>>,
) {
    if let Ok((cue_ball, cue_transform)) = cue_ball_query.get_single() {
        if cue_transform.translation.y < -10.0 {
            commands.entity(cue_ball).despawn();
        }
    }

    for (i, target_ball_transform) in pool_ball_query.iter() {
        if target_ball_transform.translation.y < -10.0 {
            commands.entity(i).despawn();
        }
    }
}

fn state_setter_in_nine_ball_game(
    mut shot_made_reader: EventReader<ShotMade>,
    mut shot_finished_reader: EventReader<ShotCompletedPhysics>,
    mut next_phase: ResMut<NextState<GamePhase>>,
) {
    for _ in shot_made_reader.read() {
        next_phase.set(GamePhase::InMotion);
    }
    for _ in shot_finished_reader.read() {
        println!("shot_complete");
        next_phase.set(GamePhase::PostShot);
    }
}

#[derive(Event)]
pub struct ShotCompletedPhysics;

fn check_if_balls_still_rolling(
    _current_phase: Res<State<GamePhase>>,
    _next_phase: ResMut<NextState<GamePhase>>,
    velocity_query: Query<&Velocity, With<PoolBalls>>,
    cue_ball_velocity_query: Query<&Velocity, With<CueBall>>,
    mut event_writer: EventWriter<ShotCompletedPhysics>,
) {
    for cue_vel in cue_ball_velocity_query.iter() {
        if cue_vel.linvel.length_squared() > EPS * EPS
            || cue_vel.angvel.length_squared() > EPS * EPS
        {
            return;
        }
    }
    for vel in velocity_query.iter() {
        if vel.linvel.length_squared() > EPS * EPS || vel.angvel.length_squared() > EPS * EPS {
            return;
        }
    }

    println!("All balls stopped. Transitioning to Phase::ShotEvaluation.");
    event_writer.send(ShotCompletedPhysics);
}

fn evaluate_shot_rules(
    first_contact_made: Res<State<FirstContactHasBeenMade>>,
    mut scratch: ResMut<NextState<Scratch>>,
) {
    println!("Evaluating shot rules...");

    if first_contact_made.get() == &FirstContactHasBeenMade::NotYet {
        println!("SCRATCH: No first contact was made!");
        scratch.set(Scratch(true));
    } else {
        println!("First contact was made.");
    }

    println!("Shot evaluation complete. Transitioning to Phase::PostShot.");
}

fn tabulate_for_nine_ball(
    mut first_contact: ResMut<NextState<FirstContactHasBeenMade>>,
    check_first_contact: Res<State<FirstContactHasBeenMade>>,
    is_scratch: Res<State<Scratch>>,
    mut scratch_setter: ResMut<NextState<Scratch>>,
    mut next_shooter: ResMut<NextState<WhoseMove>>,
    current_shooter: Res<State<WhoseMove>>,
    mut next_phase: ResMut<NextState<GamePhase>>,
    mut balls_on_table: ResMut<PoolBallsOnTable>,
    ball_query: Query<Entity, With<PoolBalls>>,
    cue_ball_query: Query<Entity, With<CueBall>>,
) {
    let mut change_shooter = true;
    let mut scratch = false;

    let ball_count = ball_query.iter().count() as u32;
    if ball_count < balls_on_table.0 {
        change_shooter = false;
    }

    balls_on_table.0 = ball_count;

    if cue_ball_query.get_single().is_err() {
        scratch = true;
        change_shooter = true;
    }
    println!("{:?} {:?}", is_scratch.get().0, change_shooter);
    if is_scratch.get().0
        || scratch
        || *check_first_contact.get() == FirstContactHasBeenMade::NotYet
    {
        next_phase.set(GamePhase::BallInHand);
    } else {
        println!("next phase set");
        next_phase.set(GamePhase::PreShot);
    }

    if change_shooter
        || is_scratch.get().0
        || *check_first_contact.get() == FirstContactHasBeenMade::NotYet
    {
        match current_shooter.get() {
            WhoseMove::Player1 => next_shooter.set(WhoseMove::Player2),
            WhoseMove::Player2 => next_shooter.set(WhoseMove::Player1),
        };
    }
    first_contact.set(FirstContactHasBeenMade::NotYet);
    scratch_setter.set(Scratch(false));
}

fn send_game_ended_on_exit(
    mut exit_events: EventReader<AppExit>,
    network_out: Res<BrowserOutbound>,
    current_state: Res<GameState>,
) {
    if !exit_events.is_empty() {
        for _ in exit_events.read() {
            info!("App shutting down: Sending GameEnded payload...");

            let mut final_packet = current_state.clone();
            final_packet.phase = GamePhase::GameEnded;

            match bincode::serialize(&final_packet) {
                Ok(data) => {
                    let _ = network_out.0.send(data);
                }
                Err(e) => {
                    eprintln!("Failed to serialize GameState: {}", e);
                }
            }
        }
    }
}

fn check_for_win_in_nine_ball(
    mut game_ended_event_writer: EventWriter<GameEndedEvent>,
    mut next_game_phase: ResMut<NextState<GamePhase>>,
    pool_ball_query: Query<&PoolBalls>,
    is_scratch: Res<State<Scratch>>,
    whose_turn: Res<State<WhoseMove>>,
    mut winner: ResMut<NextState<Winner>>,
) {
    for i in pool_ball_query.iter() {
        if i.0 == 9 {
            return;
        }
    }
    if is_scratch.get().0 {
        match whose_turn.get() {
            WhoseMove::Player1 => winner.set(Winner(WhoseMove::Player2)),
            WhoseMove::Player2 => winner.set(Winner(WhoseMove::Player1)),
        };
    } else {
        winner.set(Winner(whose_turn.get().clone()));
    }

    next_game_phase.set(GamePhase::GameEnded);
    game_ended_event_writer.send(GameEndedEvent);
}

#[derive(Event)]
pub struct GameEndedEvent;

fn game_ended_event_reader(
    mut game_ended_event_reader: EventReader<GameEndedEvent>,
    mut exit: EventWriter<AppExit>,
) {
    for _ in game_ended_event_reader.read() {
        exit.send(AppExit::Success);
    }
}

#[allow(dead_code)]
fn setup_nine_ball_game() {}

#[derive(Event)]
pub struct HumanPlayerMoveStart;

#[derive(Event)]
pub struct ComputerPlayerMoveStart;

#[derive(Event)]
pub struct ShotMade;

#[allow(dead_code)]
#[derive(States, Debug, Clone, PartialEq, Eq, Hash)]
enum MyAppState {
    LoadingScreen,
    MainMenu,
    InGame(GameVariant),
    PostGame,
}

#[allow(dead_code, non_camel_case_types)]
#[derive(States, Debug, Clone, PartialEq, Eq, Hash)]
enum GameVariant {
    nine_ball,
    eight_ball,
    straight_pool,
    one_pocket,
}

#[derive(States, Debug, Clone, PartialEq, Eq, Hash)]
enum FirstContactHasBeenMade {
    Yes,
    NotYet,
}

#[derive(States, Debug, Clone, PartialEq, Eq, Hash)]
struct Scratch(bool);

#[derive(States, Debug, Clone, PartialEq, Eq, Hash)]
struct Winner(WhoseMove);
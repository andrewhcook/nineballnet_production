use axum::{
    extract::Query,
    http::HeaderMap,
    response::Redirect,
};
use chrono::{Duration, Utc};
use loco_rs::prelude::*;
use sea_orm::{
    ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set, TransactionTrait,
};
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

use crate::models::_entities::{tactic_attempts, tactic_runs, tactics, users};

// --- Request / Response DTOs ---

#[derive(Deserialize, Debug)]
pub struct NextTacticQuery {
    #[serde(default = "default_mode")]
    pub mode: String, // "open_play" | "time_runout" | "shot_runout"
    pub min_rating: Option<i32>,
    pub max_rating: Option<i32>,
    pub archetype: Option<String>,
    pub fail_on_no_pocket: Option<bool>,
    pub run_id: Option<Uuid>,
}

fn default_mode() -> String {
    "open_play".to_string()
}

#[derive(Serialize, Debug)]
pub struct TacticPayloadResponse {
    pub tactic_id: String,
    pub title: String,
    pub archetype: String,
    pub rating: i32,
    pub mode: String,
    pub balls: serde_json::Value,
    pub cue_ball_in_hand: bool,
    pub par_shots: u32,
    pub time_limit_secs: Option<f32>,
    pub fail_on_no_pocket: bool,
    pub tags: serde_json::Value,
}

#[derive(Deserialize, Debug)]
pub struct StartRunParams {
    pub mode: String, // "time_runout" | "shot_runout"
}

#[derive(Serialize, Debug)]
pub struct StartRunResponse {
    pub run_id: String,
    pub mode: String,
    pub score: i32,
    pub tactic: TacticPayloadResponse,
}

#[derive(Deserialize, Debug)]
pub struct SubmitAttemptParams {
    pub tactic_id: Uuid,
    pub mode: String,
    pub solved: bool,
    pub fail_reason: Option<String>,
    pub shots_taken: i16,
    pub elapsed_ms: i32,
    pub shot_log: serde_json::Value,
    pub run_id: Option<Uuid>,
}

#[derive(Serialize, Debug)]
pub struct SubmitAttemptResponse {
    pub rated: bool,
    pub solved: bool,
    pub new_puzzle_rating: i32,
    pub rating_delta: i32,
    pub tactic_new_rating: i32,
    pub puzzles_solved: i32,
    pub best_timed_runout: i32,
    pub run_score: Option<i32>,
    pub run_active: bool,
}

// --- Helpers ---

fn extract_cookie_token(headers: &HeaderMap) -> String {
    headers
        .get(axum::http::header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|cookies| {
            cookies.split(';').find_map(|pair| {
                let mut parts = pair.trim().splitn(2, '=');
                match (parts.next(), parts.next()) {
                    (Some("token"), Some(val)) => Some(val.to_string()),
                    _ => None,
                }
            })
        })
        .unwrap_or_default()
}

fn normalize_mode(raw: &str) -> &'static str {
    match raw {
        "time_runout" => "time_runout",
        "shot_runout" => "shot_runout",
        _ => "open_play",
    }
}

fn build_payload(
    tactic: &tactics::Model,
    mode: &str,
    fail_on_no_pocket: bool,
) -> TacticPayloadResponse {
    let time_limit_secs = if mode == "time_runout" {
        Some(tactic.time_limit_secs as f32)
    } else {
        None
    };

    TacticPayloadResponse {
        tactic_id: tactic.id.to_string(),
        title: tactic.title.clone(),
        archetype: tactic.archetype.clone(),
        rating: tactic.rating,
        mode: mode.to_string(),
        balls: tactic.initial_balls.clone(),
        cue_ball_in_hand: tactic.cue_ball_in_hand,
        par_shots: tactic.par_shots.max(1) as u32,
        time_limit_secs,
        fail_on_no_pocket: mode == "time_runout" || fail_on_no_pocket,
        tags: tactic.tags.clone(),
    }
}

fn pick_from_candidates(candidates: Vec<tactics::Model>) -> Option<tactics::Model> {
    if candidates.is_empty() {
        return None;
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as usize)
        .unwrap_or(0);
    let idx = nanos % candidates.len();
    Some(candidates.into_iter().nth(idx).unwrap())
}

async fn select_tactic_for_user(
    db: &DatabaseConnection,
    user_id: i32,
    min_rating: i32,
    max_rating: i32,
    archetype: Option<&str>,
) -> Result<tactics::Model> {
    let cutoff = (Utc::now() - Duration::hours(24)).fixed_offset();
    let recent_ids: Vec<Uuid> = tactic_attempts::Entity::find()
        .filter(tactic_attempts::Column::UserId.eq(user_id))
        .filter(tactic_attempts::Column::CreatedAt.gte(cutoff))
        .order_by_desc(tactic_attempts::Column::CreatedAt)
        .limit(200)
        .all(db)
        .await
        .map_err(Error::DB)?
        .into_iter()
        .map(|a| a.tactic_id)
        .collect();

    let lo = min_rating.min(max_rating);
    let hi = min_rating.max(max_rating);
    let arch_filter = archetype.filter(|a| !a.is_empty() && *a != "all");

    // 1. Strict match inside rating band, excluding tactics attempted in the last 24h
    let mut q = tactics::Entity::find()
        .filter(tactics::Column::Rating.gte(lo))
        .filter(tactics::Column::Rating.lte(hi));
    if let Some(arch) = arch_filter {
        q = q.filter(tactics::Column::Archetype.eq(arch));
    }
    if !recent_ids.is_empty() {
        q = q.filter(tactics::Column::Id.is_not_in(recent_ids.clone()));
    }
    let candidates = q
        .order_by_asc(tactics::Column::AttemptsCount)
        .limit(60)
        .all(db)
        .await
        .map_err(Error::DB)?;

    if let Some(chosen) = pick_from_candidates(candidates) {
        return Ok(chosen);
    }

    // 2. Fallback: allow repeats inside the requested band
    let mut fallback = tactics::Entity::find()
        .filter(tactics::Column::Rating.gte(lo))
        .filter(tactics::Column::Rating.lte(hi));
    if let Some(arch) = arch_filter {
        fallback = fallback.filter(tactics::Column::Archetype.eq(arch));
    }
    let candidates = fallback.limit(60).all(db).await.map_err(Error::DB)?;
    if let Some(chosen) = pick_from_candidates(candidates) {
        return Ok(chosen);
    }

    // 3. Final fallback: any tactic in the database so the player is never dead-ended
    let any_batch = tactics::Entity::find()
        .limit(60)
        .all(db)
        .await
        .map_err(Error::DB)?;
    pick_from_candidates(any_batch).ok_or_else(|| {
        Error::NotFound
    })
}

fn compute_elo(player_rating: i32, tactic_rating: i32, solved: bool, player_solves: i32, tactic_attempts: i32) -> (i32, i32) {
    let expected_player = 1.0 / (1.0 + 10.0_f64.powf((tactic_rating - player_rating) as f64 / 400.0));
    let score = if solved { 1.0 } else { 0.0 };

    let k_player = if player_solves < 30 { 32.0 } else { 20.0 };
    let k_tactic = if tactic_attempts < 30 { 40.0 } else { 16.0 };

    let delta_player = (k_player * (score - expected_player)).round() as i32;
    let delta_tactic = (k_tactic * ((1.0 - score) - (1.0 - expected_player))).round() as i32;

    let new_player = (player_rating + delta_player).clamp(600, 3000);
    let new_tactic = (tactic_rating + delta_tactic).clamp(600, 3000);
    (new_player, new_tactic)
}

// --- Handlers ---

/// GET /tactics — Renders the interactive Tactics workspace
pub async fn tactics_view(
    ViewEngine(v): ViewEngine<TeraView>,
    auth_res: std::result::Result<auth::JWT, Error>,
    headers: HeaderMap,
    State(ctx): State<AppContext>,
) -> Result<Response> {
    let Ok(auth) = auth_res else {
        return Ok(Redirect::to("/api/auth/login_view").into_response());
    };

    let user = users::Model::find_by_pid(&ctx.db, &auth.claims.pid).await?;
    let token = extract_cookie_token(&headers);

    let default_min = (user.puzzle_rating - 150).max(900);
    let default_max = (user.puzzle_rating + 150).min(2300);

    format::render().view(
        &v,
        "home/tactics.html",
        data!({
            "token": token,
            "user_name": user.name,
            "puzzle_rating": user.puzzle_rating,
            "game_rating": user.game_rating,
            "puzzles_solved": user.puzzles_solved,
            "best_timed_runout": user.best_timed_runout,
            "default_min_rating": default_min,
            "default_max_rating": default_max,
        }),
    )
}

/// GET /api/tactics/next — Fetches the next graded tactic for the selected mode/range
pub async fn next_tactic(
    auth: auth::JWT,
    State(ctx): State<AppContext>,
    Query(params): Query<NextTacticQuery>,
) -> Result<Response> {
    let user = users::Model::find_by_pid(&ctx.db, &auth.claims.pid).await?;
    let mode = normalize_mode(&params.mode);

    // If continuing an active runout streak, escalate difficulty with the current streak score
    let (min_r, max_r) = if let Some(run_id) = params.run_id {
        if let Some(run) = tactic_runs::Entity::find_by_id(run_id)
            .one(&ctx.db)
            .await
            .map_err(Error::DB)?
        {
            if run.user_id == user.id && run.status == "active" {
                let target = (user.puzzle_rating - 200 + run.score * 45).clamp(900, 2250);
                (target - 120, target + 120)
            } else {
                (
                    params.min_rating.unwrap_or(user.puzzle_rating - 150),
                    params.max_rating.unwrap_or(user.puzzle_rating + 150),
                )
            }
        } else {
            (
                params.min_rating.unwrap_or(user.puzzle_rating - 150),
                params.max_rating.unwrap_or(user.puzzle_rating + 150),
            )
        }
    } else {
        (
            params.min_rating.unwrap_or(user.puzzle_rating - 150),
            params.max_rating.unwrap_or(user.puzzle_rating + 150),
        )
    };

    let tactic = select_tactic_for_user(
        &ctx.db,
        user.id,
        min_r,
        max_r,
        params.archetype.as_deref(),
    )
    .await?;

    // Track current tactic on active run if applicable
    if let Some(run_id) = params.run_id {
        if let Some(run) = tactic_runs::Entity::find_by_id(run_id)
            .one(&ctx.db)
            .await
            .map_err(Error::DB)?
        {
            if run.user_id == user.id && run.status == "active" {
                let mut active: tactic_runs::ActiveModel = run.into();
                active.current_tactic_id = Set(Some(tactic.id));
                let _ = active.update(&ctx.db).await;
            }
        }
    }

    let fail_on_no_pocket = params.fail_on_no_pocket.unwrap_or(mode == "time_runout");
    format::json(build_payload(&tactic, mode, fail_on_no_pocket))
}

/// POST /api/tactics/runs/start — Starts a multi-tactic Time-Based or Shot-Based Runout streak
pub async fn start_run(
    auth: auth::JWT,
    State(ctx): State<AppContext>,
    Json(params): Json<StartRunParams>,
) -> Result<Response> {
    let user = users::Model::find_by_pid(&ctx.db, &auth.claims.pid).await?;
    let mode = normalize_mode(&params.mode);
    if mode == "open_play" {
        return Err(Error::BadRequest(
            "Runout sessions require time_runout or shot_runout mode".into(),
        ));
    }

    // Start 200 points below puzzle rating and ramp up each clear
    let start_target = (user.puzzle_rating - 200).clamp(900, 2100);
    let tactic = select_tactic_for_user(&ctx.db, user.id, start_target - 120, start_target + 120, None).await?;

    let run_id = Uuid::new_v4();
    let run_model = tactic_runs::ActiveModel {
        id: Set(run_id),
        user_id: Set(user.id),
        mode: Set(mode.to_string()),
        status: Set("active".to_string()),
        score: Set(0),
        remaining_ms: Set(if mode == "time_runout" {
            Some(tactic.time_limit_secs as i32 * 1000)
        } else {
            None
        }),
        remaining_shots: Set(if mode == "shot_runout" {
            Some(tactic.par_shots as i32)
        } else {
            None
        }),
        current_tactic_id: Set(Some(tactic.id)),
        ..Default::default()
    };
    run_model.insert(&ctx.db).await.map_err(Error::DB)?;

    format::json(StartRunResponse {
        run_id: run_id.to_string(),
        mode: mode.to_string(),
        score: 0,
        tactic: build_payload(&tactic, mode, mode == "time_runout"),
    })
}

/// POST /api/tactics/attempt — Records a finished tactic, updates player & puzzle Elo ratings
pub async fn submit_attempt(
    auth: auth::JWT,
    State(ctx): State<AppContext>,
    Json(params): Json<SubmitAttemptParams>,
) -> Result<Response> {
    let user = users::Model::find_by_pid(&ctx.db, &auth.claims.pid).await?;
    let mode = normalize_mode(&params.mode);

    let txn = ctx.db.begin().await.map_err(Error::DB)?;

    let tactic = tactics::Entity::find_by_id(params.tactic_id)
        .one(&txn)
        .await
        .map_err(Error::DB)?
        .ok_or(Error::NotFound)?;

    // Anti-farming: only rate the first attempt on a tactic within 24 hours
    let cutoff = (Utc::now() - Duration::hours(24)).fixed_offset();
    let already_attempted = tactic_attempts::Entity::find()
        .filter(tactic_attempts::Column::UserId.eq(user.id))
        .filter(tactic_attempts::Column::TacticId.eq(tactic.id))
        .filter(tactic_attempts::Column::CreatedAt.gte(cutoff))
        .one(&txn)
        .await
        .map_err(Error::DB)?
        .is_some();

    let rated = !already_attempted;
    let player_before = user.puzzle_rating;
    let tactic_before = tactic.rating;

    let (player_after, tactic_after) = if rated {
        compute_elo(
            player_before,
            tactic_before,
            params.solved,
            user.puzzles_solved,
            tactic.attempts_count,
        )
    } else {
        (player_before, tactic_before)
    };

    let mut new_puzzles_solved = user.puzzles_solved;
    let mut new_best_timed = user.best_timed_runout;
    let mut run_score: Option<i32> = None;
    let mut run_active = false;

    if rated {
        if params.solved {
            new_puzzles_solved += 1;
        }
        let mut active_tactic: tactics::ActiveModel = tactic.clone().into();
        active_tactic.rating = Set(tactic_after);
        active_tactic.attempts_count = Set(tactic.attempts_count + 1);
        if params.solved {
            active_tactic.solves_count = Set(tactic.solves_count + 1);
        }
        active_tactic.update(&txn).await.map_err(Error::DB)?;
    }

    // Update active runout streak if provided
    if let Some(run_id) = params.run_id {
        if let Some(run) = tactic_runs::Entity::find_by_id(run_id)
            .one(&txn)
            .await
            .map_err(Error::DB)?
        {
            if run.user_id == user.id && run.status == "active" {
                let mut active_run: tactic_runs::ActiveModel = run.clone().into();
                if params.solved {
                    let next_score = run.score + 1;
                    active_run.score = Set(next_score);
                    run_score = Some(next_score);
                    run_active = true;
                    if run.mode == "time_runout" && next_score > new_best_timed {
                        new_best_timed = next_score;
                    }
                } else {
                    active_run.status = Set("failed".to_string());
                    active_run.ended_at = Set(Some(Utc::now().fixed_offset()));
                    run_score = Some(run.score);
                    run_active = false;
                }
                active_run.update(&txn).await.map_err(Error::DB)?;
            }
        }
    }

    // Persist user rating & stats
    if rated || new_best_timed != user.best_timed_runout {
        let mut active_user: users::ActiveModel = user.clone().into();
        active_user.puzzle_rating = Set(player_after);
        active_user.puzzles_solved = Set(new_puzzles_solved);
        active_user.best_timed_runout = Set(new_best_timed);
        active_user.update(&txn).await.map_err(Error::DB)?;
    }

    // Insert attempt log
    let attempt = tactic_attempts::ActiveModel {
        id: Set(Uuid::new_v4()),
        user_id: Set(user.id),
        tactic_id: Set(tactic.id),
        mode: Set(mode.to_string()),
        solved: Set(params.solved),
        fail_reason: Set(params.fail_reason),
        shots_taken: Set(params.shots_taken),
        elapsed_ms: Set(params.elapsed_ms),
        shot_log: Set(params.shot_log),
        player_rating_before: Set(player_before),
        player_rating_after: Set(player_after),
        tactic_rating_before: Set(tactic_before),
        tactic_rating_after: Set(tactic_after),
        ..Default::default()
    };
    attempt.insert(&txn).await.map_err(Error::DB)?;

    txn.commit().await.map_err(Error::DB)?;

    format::json(SubmitAttemptResponse {
        rated,
        solved: params.solved,
        new_puzzle_rating: player_after,
        rating_delta: player_after - player_before,
        tactic_new_rating: tactic_after,
        puzzles_solved: new_puzzles_solved,
        best_timed_runout: new_best_timed,
        run_score,
        run_active,
    })
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/tactics", get(tactics_view))
        .add("/api/tactics/next", get(next_tactic))
        .add("/api/tactics/runs/start", post(start_run))
        .add("/api/tactics/attempt", post(submit_attempt))
}
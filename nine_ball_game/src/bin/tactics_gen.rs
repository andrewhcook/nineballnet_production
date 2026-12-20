use clap::Parser;
use nine_ball_game::{
    TacticBallSpec, CUE_BALL_RADIUS, STANDARD_BALL_RADIUS, TABLE_LENGTH, TABLE_WIDTH,
};
use serde::Serialize;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(about = "Generate a graded nine-ball tactics database (SQL + JSON)")]
struct Args {
    /// Total tactics to generate
    #[arg(long, default_value_t = 1500)]
    count: usize,

    /// Deterministic PRNG seed
    #[arg(long, default_value_t = 9_000_009)]
    seed: u64,

    /// Output SQL seed file path
    #[arg(long, default_value = "seed_tactics.sql")]
    out_sql: PathBuf,

    /// Output JSON file path
    #[arg(long, default_value = "seed_tactics.json")]
    out_json: PathBuf,
}

#[derive(Serialize, Debug, Clone)]
struct GeneratedTactic {
    id: String,
    slug: String,
    title: String,
    archetype: String,
    initial_balls: Vec<TacticBallSpec>,
    cue_ball_in_hand: bool,
    ball_count: i16,
    par_shots: i16,
    time_limit_secs: i16,
    tags: Vec<String>,
    seed_rating: i32,
}

#[derive(Clone, Copy)]
struct Vec2 {
    x: f32,
    z: f32,
}

impl Vec2 {
    fn new(x: f32, z: f32) -> Self {
        Self { x, z }
    }
    fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.z - o.z)
    }
    fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.z + o.z)
    }
    fn scale(self, s: f32) -> Self {
        Self::new(self.x * s, self.z * s)
    }
    fn len(self) -> f32 {
        (self.x * self.x + self.z * self.z).sqrt()
    }
    fn norm(self) -> Self {
        let l = self.len();
        if l < 1e-6 {
            Self::new(0.0, 1.0)
        } else {
            Self::new(self.x / l, self.z / l)
        }
    }
    fn dot(self, o: Self) -> f32 {
        self.x * o.x + self.z * o.z
    }
    fn dist(self, o: Self) -> f32 {
        self.sub(o).len()
    }
}

/// Self-contained SplitMix64 PRNG for reproducible generation across rand versions.
struct DetRng(u64);

impl DetRng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn f32(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) / ((1u32 << 24) as f32)
    }
    fn range_f32(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.f32()
    }
    fn range_usize(&mut self, lo: usize, hi_exclusive: usize) -> usize {
        lo + (self.next_u64() as usize % (hi_exclusive - lo))
    }
    fn uuid_v4(&mut self) -> String {
        let a = self.next_u64();
        let b = self.next_u64();
        let time_low = (a >> 32) as u32;
        let time_mid = ((a >> 16) & 0xFFFF) as u16;
        let time_hi = (((a & 0x0FFF) as u16) | 0x4000);
        let clk_seq = ((((b >> 48) as u16) & 0x3FFF) | 0x8000);
        let node = b & 0x0000_FFFF_FFFF_FFFF;
        format!("{time_low:08x}-{time_mid:04x}-{time_hi:04x}-{clk_seq:04x}-{node:012x}")
    }
}

fn pockets() -> [Vec2; 6] {
    [
        Vec2::new(-(TABLE_WIDTH - 0.012), -(TABLE_LENGTH - 0.012)),
        Vec2::new(TABLE_WIDTH - 0.012, -(TABLE_LENGTH - 0.012)),
        Vec2::new(-(TABLE_WIDTH - 0.012), TABLE_LENGTH - 0.012),
        Vec2::new(TABLE_WIDTH - 0.012, TABLE_LENGTH - 0.012),
        Vec2::new(-(TABLE_WIDTH + 0.012), 0.0),
        Vec2::new(TABLE_WIDTH + 0.012, 0.0),
    ]
}

fn playable_bounds() -> (f32, f32) {
    // Inner cushion face is at TABLE_WIDTH - 0.02 and TABLE_LENGTH - 0.02
    let margin = 0.02 + STANDARD_BALL_RADIUS + 0.04;
    (TABLE_WIDTH - margin, TABLE_LENGTH - margin)
}

fn inside_table(p: Vec2) -> bool {
    let (max_x, max_z) = playable_bounds();
    if p.x.abs() > max_x || p.z.abs() > max_z {
        return false;
    }
    // Keep balls outside pocket drop mouths so they don't fall on spawn
    for pk in pockets() {
        if p.dist(pk) < 0.115 {
            return false;
        }
    }
    true
}

fn non_overlapping(p: Vec2, existing: &[TacticBallSpec]) -> bool {
    let min_sep = STANDARD_BALL_RADIUS + CUE_BALL_RADIUS + 0.014;
    existing
        .iter()
        .all(|b| p.dist(Vec2::new(b.x, b.z)) >= min_sep)
}

fn random_valid_pos(rng: &mut DetRng, existing: &[TacticBallSpec]) -> Option<Vec2> {
    let (max_x, max_z) = playable_bounds();
    for _ in 0..120 {
        let p = Vec2::new(rng.range_f32(-max_x, max_x), rng.range_f32(-max_z, max_z));
        if inside_table(p) && non_overlapping(p, existing) {
            return Some(p);
        }
    }
    None
}

/// Shortest distance from point `c` to segment `a -> b`.
fn point_to_segment_dist(a: Vec2, b: Vec2, c: Vec2) -> f32 {
    let ab = b.sub(a);
    let len_sq = ab.dot(ab);
    if len_sq < 1e-8 {
        return c.dist(a);
    }
    let t = (c.sub(a).dot(ab) / len_sq).clamp(0.0, 1.0);
    let proj = a.add(ab.scale(t));
    c.dist(proj)
}

fn corridor_clear(a: Vec2, b: Vec2, ignore_nums: &[u32], balls: &[TacticBallSpec]) -> bool {
    let clearance = STANDARD_BALL_RADIUS * 2.15;
    for ball in balls {
        if ball.is_cue || ignore_nums.contains(&ball.number) {
            continue;
        }
        let c = Vec2::new(ball.x, ball.z);
        if point_to_segment_dist(a, b, c) < clearance {
            return false;
        }
    }
    true
}

/// Returns (best_cut_severity [0..1], normalized_pocket_dist, obstructed_pockets_count).
fn evaluate_first_shot(cue: Vec2, target_num: u32, balls: &[TacticBallSpec]) -> (f32, f32, usize) {
    let target = balls
        .iter()
        .find(|b| !b.is_cue && b.number == target_num)
        .map(|b| Vec2::new(b.x, b.z))
        .unwrap_or(Vec2::new(0.0, 0.0));

    let mut best_cut = 1.0_f32;
    let mut best_dist = 1.0_f32;
    let mut open_pockets = 0usize;

    let to_target = target.sub(cue).norm();
    for pk in pockets() {
        let obj_to_pk = pk.sub(target);
        let dist = obj_to_pk.len();
        let dir_pk = obj_to_pk.norm();
        let align = to_target.dot(dir_pk);

        // Must be a forward cut (< ~80 degrees) and clear to the pocket
        if align > 0.18 && corridor_clear(target, pk, &[target_num], balls) {
            open_pockets += 1;
            let cut_sev = (1.0 - align).clamp(0.0, 1.0);
            if cut_sev < best_cut {
                best_cut = cut_sev;
                best_dist = (dist / (TABLE_LENGTH * 2.0)).clamp(0.0, 1.0);
            }
        }
    }

    let cue_obstructed = !corridor_clear(cue, target, &[target_num], balls);
    let obstruction_penalty = usize::from(cue_obstructed) + usize::from(open_pockets == 0);
    (best_cut, best_dist, obstruction_penalty)
}

fn grade_tactic(
    balls: &[TacticBallSpec],
    cue_in_hand: bool,
    par_shots: i16,
    is_combo: bool,
    is_snooker: bool,
) -> i32 {
    let obj_balls: Vec<&TacticBallSpec> = balls.iter().filter(|b| !b.is_cue).collect();
    let n_balls = obj_balls.len() as f32;
    let lowest_num = obj_balls.iter().map(|b| b.number).min().unwrap_or(9);

    let (cut_sev, pocket_dist, obstructions) = if let Some(cue) = balls.iter().find(|b| b.is_cue) {
        evaluate_first_shot(Vec2::new(cue.x, cue.z), lowest_num, balls)
    } else {
        (0.25, 0.45, 0)
    };

    let mut rating = 950.0
        + 115.0 * (n_balls - 1.0)
        + 290.0 * cut_sev
        + 150.0 * pocket_dist
        + 190.0 * (obstructions as f32);

    if cue_in_hand {
        rating -= 130.0;
    }
    if is_combo {
        rating += 170.0;
    }
    if is_snooker {
        rating += 260.0;
    }
    if par_shots < obj_balls.len() as i16 {
        rating += 110.0;
    }

    rating.round().clamp(900.0, 2300.0) as i32
}

fn gen_single_nine(rng: &mut DetRng, idx: usize) -> Option<GeneratedTactic> {
    let pk = pockets()[rng.range_usize(0, 6)];
    let mut balls = Vec::new();

    // Place 9-ball along a ray back from chosen pocket
    let center = Vec2::new(0.0, 0.0);
    let to_center = center.sub(pk).norm();
    let angle_jitter = rng.range_f32(-0.55, 0.55);
    let (s, c) = angle_jitter.sin_cos();
    let dir = Vec2::new(
        to_center.x * c - to_center.z * s,
        to_center.x * s + to_center.z * c,
    );
    let dist_9 = rng.range_f32(0.22, 1.35);
    let pos_9 = pk.add(dir.scale(dist_9));
    if !inside_table(pos_9) {
        return None;
    }
    balls.push(TacticBallSpec {
        number: 9,
        x: pos_9.x,
        z: pos_9.z,
        is_cue: false,
    });

    // Place cue ball creating a solvable cut angle (0..68 deg)
    let cut_angle = rng.range_f32(-1.18, 1.18);
    let (cs, cc) = cut_angle.sin_cos();
    let cue_dir = Vec2::new(dir.x * cc - dir.z * cs, dir.x * cs + dir.z * cc);
    let dist_cue = rng.range_f32(0.20, 1.20);
    let pos_cue = pos_9.add(cue_dir.scale(dist_cue));
    if !inside_table(pos_cue) || !non_overlapping(pos_cue, &balls) {
        return None;
    }
    balls.push(TacticBallSpec {
        number: 0,
        x: pos_cue.x,
        z: pos_cue.z,
        is_cue: true,
    });

    let seed_rating = grade_tactic(&balls, false, 1, false, false);
    let mut tags = vec!["finish".to_string(), "single-ball".to_string()];
    if cut_angle.abs() > 0.72 {
        tags.push("thin-cut".to_string());
    }
    if dist_9 > 0.90 {
        tags.push("long-pot".to_string());
    }

    Some(GeneratedTactic {
        id: rng.uuid_v4(),
        slug: format!("tactic-finish-{idx:05}"),
        title: format!("9-Ball Finish #{idx}"),
        archetype: "single_finish".into(),
        initial_balls: balls,
        cue_ball_in_hand: false,
        ball_count: 1,
        par_shots: 1,
        time_limit_secs: 25,
        tags,
        seed_rating,
    })
}

fn gen_positional_runout(rng: &mut DetRng, idx: usize, count: usize) -> Option<GeneratedTactic> {
    let mut balls = Vec::new();
    let start_num = 10 - count as u32;

    // Back-construct from 9-ball down to lowest ball
    for n in (start_num..=9).rev() {
        let p = random_valid_pos(rng, &balls)?;
        balls.push(TacticBallSpec {
            number: n,
            x: p.x,
            z: p.z,
            is_cue: false,
        });
    }

    let cue_in_hand = rng.f32() < 0.20;
    if !cue_in_hand {
        // Place cue ball with a clear line of sight to the lowest ball
        let lowest = balls.iter().find(|b| b.number == start_num)?;
        let lowest_pos = Vec2::new(lowest.x, lowest.z);
        let mut placed = false;
        for _ in 0..80 {
            if let Some(c) = random_valid_pos(rng, &balls) {
                if corridor_clear(c, lowest_pos, &[start_num], &balls) {
                    balls.push(TacticBallSpec {
                        number: 0,
                        x: c.x,
                        z: c.z,
                        is_cue: true,
                    });
                    placed = true;
                    break;
                }
            }
        }
        if !placed {
            return None;
        }
    }

    let par_shots = count as i16;
    let time_limit = (20 + count * 14) as i16;
    let seed_rating = grade_tactic(&balls, cue_in_hand, par_shots, false, false);
    let archetype = if count <= 3 {
        "short_runout"
    } else {
        "full_runout"
    };
    let mut tags = vec!["runout".to_string(), format!("{count}-ball")];
    if cue_in_hand {
        tags.push("ball-in-hand".to_string());
    }

    Some(GeneratedTactic {
        id: rng.uuid_v4(),
        slug: format!("tactic-runout-{count}b-{idx:05}"),
        title: format!("{count}-Ball Runout #{idx}"),
        archetype: archetype.into(),
        initial_balls: balls,
        cue_ball_in_hand: cue_in_hand,
        ball_count: count as i16,
        par_shots,
        time_limit_secs: time_limit,
        tags,
        seed_rating,
    })
}

fn gen_combo_tactic(rng: &mut DetRng, idx: usize) -> Option<GeneratedTactic> {
    let pk = pockets()[rng.range_usize(0, 6)];
    let to_center = Vec2::new(0.0, 0.0).sub(pk).norm();
    let jitter = rng.range_f32(-0.42, 0.42);
    let (s, c) = jitter.sin_cos();
    let ray = Vec2::new(
        to_center.x * c - to_center.z * s,
        to_center.x * s + to_center.z * c,
    );

    let d9 = rng.range_f32(0.16, 0.45);
    let pos_9 = pk.add(ray.scale(d9));
    let d_low = d9 + rng.range_f32(0.12, 0.38);
    let pos_low = pk.add(ray.scale(d_low));
    let low_num = rng.range_usize(5, 9) as u32;

    if !inside_table(pos_9) || !inside_table(pos_low) {
        return None;
    }

    let mut balls = vec![
        TacticBallSpec {
            number: 9,
            x: pos_9.x,
            z: pos_9.z,
            is_cue: false,
        },
        TacticBallSpec {
            number: low_num,
            x: pos_low.x,
            z: pos_low.z,
            is_cue: false,
        },
    ];
    if !non_overlapping(pos_low, &balls[..1]) {
        return None;
    }

    // Add 1-2 extra intermediate object balls for realistic table context
    for extra in (low_num + 1)..9 {
        if let Some(p) = random_valid_pos(rng, &balls) {
            if point_to_segment_dist(pos_low, pk, p) > STANDARD_BALL_RADIUS * 3.0 {
                balls.push(TacticBallSpec {
                    number: extra,
                    x: p.x,
                    z: p.z,
                    is_cue: false,
                });
            }
        }
    }

    // Cue ball behind the low ball with slight angle
    let cue_ang = rng.range_f32(-0.55, 0.55);
    let (cs, cc) = cue_ang.sin_cos();
    let cue_dir = Vec2::new(ray.x * cc - ray.z * cs, ray.x * cs + ray.z * cc);
    let pos_cue = pos_low.add(cue_dir.scale(rng.range_f32(0.24, 0.72)));
    if !inside_table(pos_cue)
        || !non_overlapping(pos_cue, &balls)
        || !corridor_clear(pos_cue, pos_low, &[low_num], &balls)
    {
        return None;
    }
    balls.push(TacticBallSpec {
        number: 0,
        x: pos_cue.x,
        z: pos_cue.z,
        is_cue: true,
    });

    let ball_count = balls.iter().filter(|b| !b.is_cue).count() as i16;
    let seed_rating = grade_tactic(&balls, false, 1, true, false);

    Some(GeneratedTactic {
        id: rng.uuid_v4(),
        slug: format!("tactic-combo-{idx:05}"),
        title: format!("{low_num}-9 Combination #{idx}"),
        archetype: "combo".into(),
        initial_balls: balls,
        cue_ball_in_hand: false,
        ball_count,
        par_shots: 1,
        time_limit_secs: 35,
        tags: vec!["combo".into(), "early-9".into()],
        seed_rating,
    })
}

fn gen_snooker_kick(rng: &mut DetRng, idx: usize) -> Option<GeneratedTactic> {
    let mut balls = Vec::new();
    let p_target = random_valid_pos(rng, &balls)?;
    balls.push(TacticBallSpec {
        number: 8,
        x: p_target.x,
        z: p_target.z,
        is_cue: false,
    });

    // Place cue ball at least 0.55m away so a blocker fits cleanly between them
    let mut p_cue = None;
    for _ in 0..60 {
        if let Some(c) = random_valid_pos(rng, &balls) {
            if c.dist(p_target) >= 0.55 {
                p_cue = Some(c);
                break;
            }
        }
    }
    let p_cue = p_cue?;

    // Place 9-ball directly on the cue -> 8-ball segment as the snooker blocker
    let t = rng.range_f32(0.32, 0.68);
    let p_block = p_cue.add(p_target.sub(p_cue).scale(t));
    if !inside_table(p_block) || !non_overlapping(p_block, &balls) {
        return None;
    }
    balls.push(TacticBallSpec {
        number: 9,
        x: p_block.x,
        z: p_block.z,
        is_cue: false,
    });
    balls.push(TacticBallSpec {
        number: 0,
        x: p_cue.x,
        z: p_cue.z,
        is_cue: true,
    });

    let seed_rating = grade_tactic(&balls, false, 3, false, true);

    Some(GeneratedTactic {
        id: rng.uuid_v4(),
        slug: format!("tactic-kick-{idx:05}"),
        title: format!("Snooker Kick Escape #{idx}"),
        archetype: "snooker_kick".into(),
        initial_balls: balls,
        cue_ball_in_hand: false,
        ball_count: 2,
        par_shots: 3,
        time_limit_secs: 45,
        tags: vec!["kick".into(), "snooker".into(), "rail".into()],
        seed_rating,
    })
}

fn sql_escape(s: &str) -> String {
    s.replace('\'', "''")
}

fn main() {
    let args = Args::parse();
    let mut rng = DetRng::new(args.seed);
    let mut tactics: Vec<GeneratedTactic> = Vec::with_capacity(args.count);

    let mut attempts = 0usize;
    while tactics.len() < args.count && attempts < args.count * 25 {
        attempts += 1;
        let idx = tactics.len() + 1;
        let roll = rng.range_usize(0, 100);
        let generated = match roll {
            0..=24 => gen_single_nine(&mut rng, idx),
            25..=59 => {
                let n = rng.range_usize(2, 4); // 2 or 3 balls
                gen_positional_runout(&mut rng, idx, n)
            }
            60..=79 => {
                let n = rng.range_usize(4, 7); // 4, 5, or 6 balls
                gen_positional_runout(&mut rng, idx, n)
            }
            80..=91 => gen_combo_tactic(&mut rng, idx),
            _ => gen_snooker_kick(&mut rng, idx),
        };

        if let Some(t) = generated {
            tactics.push(t);
        }
    }

    // Write JSON export
    let json_file = File::create(&args.out_json).expect("create JSON output");
    serde_json::to_writer_pretty(BufWriter::new(json_file), &tactics).expect("write JSON");

    // Write portable SQL seed script (PostgreSQL + SQLite compatible)
    let sql_file = File::create(&args.out_sql).expect("create SQL output");
    let mut w = BufWriter::new(sql_file);
    writeln!(w, "BEGIN;").unwrap();
    for t in &tactics {
        let balls_json = sql_escape(&serde_json::to_string(&t.initial_balls).unwrap());
        let tags_json = sql_escape(&serde_json::to_string(&t.tags).unwrap());
        let title = sql_escape(&t.title);
        let slug = sql_escape(&t.slug);
        let archetype = sql_escape(&t.archetype);
        let in_hand = if t.cue_ball_in_hand { "TRUE" } else { "FALSE" };

        writeln!(
            w,
            "INSERT INTO tactics (id, slug, title, archetype, initial_balls, cue_ball_in_hand, ball_count, par_shots, time_limit_secs, tags, seed_rating, rating, rating_deviation, attempts_count, solves_count) VALUES ('{}', '{}', '{}', '{}', '{}', {}, {}, {}, {}, '{}', {}, {}, 200.0, 0, 0) ON CONFLICT (slug) DO NOTHING;",
            t.id,
            slug,
            title,
            archetype,
            balls_json,
            in_hand,
            t.ball_count,
            t.par_shots,
            t.time_limit_secs,
            tags_json,
            t.seed_rating,
            t.seed_rating,
        )
        .unwrap();
    }
    writeln!(w, "COMMIT;").unwrap();

    println!(
        "Generated {} tactics -> {} & {}",
        tactics.len(),
        args.out_sql.display(),
        args.out_json.display()
    );
}
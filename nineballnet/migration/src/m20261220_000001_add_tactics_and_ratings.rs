use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // 1. Add dual 1500 ratings & puzzle stats to users (one column per ALTER for SQLite compatibility)
        manager
            .alter_table(
                Table::alter()
                    .table(Users::Table)
                    .add_column(
                        ColumnDef::new(Users::GameRating)
                            .integer()
                            .not_null()
                            .default(1500),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .alter_table(
                Table::alter()
                    .table(Users::Table)
                    .add_column(
                        ColumnDef::new(Users::PuzzleRating)
                            .integer()
                            .not_null()
                            .default(1500),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .alter_table(
                Table::alter()
                    .table(Users::Table)
                    .add_column(
                        ColumnDef::new(Users::PuzzlesSolved)
                            .integer()
                            .not_null()
                            .default(0),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .alter_table(
                Table::alter()
                    .table(Users::Table)
                    .add_column(
                        ColumnDef::new(Users::BestTimedRunout)
                            .integer()
                            .not_null()
                            .default(0),
                    )
                    .to_owned(),
            )
            .await?;

        // 2. Create tactics table
        manager
            .create_table(
                Table::create()
                    .table(Tactics::Table)
                    .if_not_exists()
                    .col(ColumnDef::new(Tactics::Id).uuid().not_null().primary_key())
                    .col(
                        ColumnDef::new(Tactics::Slug)
                            .string_len(64)
                            .not_null()
                            .unique_key(),
                    )
                    .col(ColumnDef::new(Tactics::Title).string_len(120).not_null())
                    .col(
                        ColumnDef::new(Tactics::Archetype)
                            .string_len(32)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(Tactics::InitialBalls)
                            .json_binary()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(Tactics::CueBallInHand)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(
                        ColumnDef::new(Tactics::BallCount)
                            .small_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(Tactics::ParShots)
                            .small_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(Tactics::TimeLimitSecs)
                            .small_integer()
                            .not_null()
                            .default(60),
                    )
                    .col(ColumnDef::new(Tactics::Tags).json_binary().not_null())
                    .col(ColumnDef::new(Tactics::SeedRating).integer().not_null())
                    .col(ColumnDef::new(Tactics::Rating).integer().not_null())
                    .col(
                        ColumnDef::new(Tactics::RatingDeviation)
                            .double()
                            .not_null()
                            .default(200.0),
                    )
                    .col(
                        ColumnDef::new(Tactics::AttemptsCount)
                            .integer()
                            .not_null()
                            .default(0),
                    )
                    .col(
                        ColumnDef::new(Tactics::SolvesCount)
                            .integer()
                            .not_null()
                            .default(0),
                    )
                    .col(
                        ColumnDef::new(Tactics::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null()
                            .default(Expr::current_timestamp()),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_tactics_rating")
                    .table(Tactics::Table)
                    .col(Tactics::Rating)
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_tactics_archetype_rating")
                    .table(Tactics::Table)
                    .col(Tactics::Archetype)
                    .col(Tactics::Rating)
                    .to_owned(),
            )
            .await?;

        // 3. Create tactic_attempts table
        manager
            .create_table(
                Table::create()
                    .table(TacticAttempts::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(TacticAttempts::Id)
                            .uuid()
                            .not_null()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(TacticAttempts::UserId).integer().not_null())
                    .col(ColumnDef::new(TacticAttempts::TacticId).uuid().not_null())
                    .col(
                        ColumnDef::new(TacticAttempts::Mode)
                            .string_len(24)
                            .not_null(),
                    )
                    .col(ColumnDef::new(TacticAttempts::Solved).boolean().not_null())
                    .col(ColumnDef::new(TacticAttempts::FailReason).string_len(32).null())
                    .col(
                        ColumnDef::new(TacticAttempts::ShotsTaken)
                            .small_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(TacticAttempts::ElapsedMs)
                            .integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(TacticAttempts::ShotLog)
                            .json_binary()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(TacticAttempts::PlayerRatingBefore)
                            .integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(TacticAttempts::PlayerRatingAfter)
                            .integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(TacticAttempts::TacticRatingBefore)
                            .integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(TacticAttempts::TacticRatingAfter)
                            .integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(TacticAttempts::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null()
                            .default(Expr::current_timestamp()),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_tactic_attempts_user")
                            .from(TacticAttempts::Table, TacticAttempts::UserId)
                            .to(Users::Table, Users::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_tactic_attempts_tactic")
                            .from(TacticAttempts::Table, TacticAttempts::TacticId)
                            .to(Tactics::Table, Tactics::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_tactic_attempts_user_tactic")
                    .table(TacticAttempts::Table)
                    .col(TacticAttempts::UserId)
                    .col(TacticAttempts::TacticId)
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_tactic_attempts_user_created")
                    .table(TacticAttempts::Table)
                    .col(TacticAttempts::UserId)
                    .col(TacticAttempts::CreatedAt)
                    .to_owned(),
            )
            .await?;

        // 4. Create tactic_runs table (tracks multi-tactic timed & shot-based runout streaks)
        manager
            .create_table(
                Table::create()
                    .table(TacticRuns::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(TacticRuns::Id)
                            .uuid()
                            .not_null()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(TacticRuns::UserId).integer().not_null())
                    .col(ColumnDef::new(TacticRuns::Mode).string_len(24).not_null())
                    .col(ColumnDef::new(TacticRuns::Status).string_len(16).not_null())
                    .col(
                        ColumnDef::new(TacticRuns::Score)
                            .integer()
                            .not_null()
                            .default(0),
                    )
                    .col(ColumnDef::new(TacticRuns::RemainingMs).integer().null())
                    .col(ColumnDef::new(TacticRuns::RemainingShots).integer().null())
                    .col(ColumnDef::new(TacticRuns::CurrentTacticId).uuid().null())
                    .col(
                        ColumnDef::new(TacticRuns::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null()
                            .default(Expr::current_timestamp()),
                    )
                    .col(
                        ColumnDef::new(TacticRuns::EndedAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_tactic_runs_user")
                            .from(TacticRuns::Table, TacticRuns::UserId)
                            .to(Users::Table, Users::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_tactic_runs_tactic")
                            .from(TacticRuns::Table, TacticRuns::CurrentTacticId)
                            .to(Tactics::Table, Tactics::Id)
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_tactic_runs_user_status")
                    .table(TacticRuns::Table)
                    .col(TacticRuns::UserId)
                    .col(TacticRuns::Status)
                    .to_owned(),
            )
            .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(TacticRuns::Table).if_exists().to_owned())
            .await?;
        manager
            .drop_table(
                Table::drop()
                    .table(TacticAttempts::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(Table::drop().table(Tactics::Table).if_exists().to_owned())
            .await?;

        for col in [
            Users::BestTimedRunout,
            Users::PuzzlesSolved,
            Users::PuzzleRating,
            Users::GameRating,
        ] {
            manager
                .alter_table(
                    Table::alter()
                        .table(Users::Table)
                        .drop_column(col)
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }
}

#[derive(DeriveIden)]
enum Users {
    Table,
    Id,
    GameRating,
    PuzzleRating,
    PuzzlesSolved,
    BestTimedRunout,
}

#[derive(DeriveIden)]
enum Tactics {
    Table,
    Id,
    Slug,
    Title,
    Archetype,
    InitialBalls,
    CueBallInHand,
    BallCount,
    ParShots,
    TimeLimitSecs,
    Tags,
    SeedRating,
    Rating,
    RatingDeviation,
    AttemptsCount,
    SolvesCount,
    CreatedAt,
}

#[derive(DeriveIden)]
enum TacticAttempts {
    Table,
    Id,
    UserId,
    TacticId,
    Mode,
    Solved,
    FailReason,
    ShotsTaken,
    ElapsedMs,
    ShotLog,
    PlayerRatingBefore,
    PlayerRatingAfter,
    TacticRatingBefore,
    TacticRatingAfter,
    CreatedAt,
}

#[derive(DeriveIden)]
enum TacticRuns {
    Table,
    Id,
    UserId,
    Mode,
    Status,
    Score,
    RemainingMs,
    RemainingShots,
    CurrentTacticId,
    CreatedAt,
    EndedAt,
}
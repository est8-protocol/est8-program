use anchor_lang::prelude::*;

/// Fee and redemption rates are millionths: 4_250 is 0.425%.
pub const PPM: u64 = 1_000_000;
/// One Reward Window. Windows start at 00:00, 08:00 and 16:00 UTC, because the Unix epoch does.
pub const WINDOW_SECONDS: i64 = 28_800;

/// Limits the authority cannot leave.
pub const MAX_TOTAL_FEE_PPM: u32 = 50_000;
pub const MIN_REDEMPTION_PPM: u32 = 900_000;

pub const PAUSE_TRADE: u8 = 1;
pub const PAUSE_STAKE: u8 = 2;
pub const PAUSE_REDEEM: u8 = 4;

#[derive(AnchorSerialize, AnchorDeserialize, InitSpace, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    pub team: Pubkey,
    pub liquidity: Pubkey,
    pub stakers_ppm: u32,
    pub reserve_ppm: u32,
    pub team_ppm: u32,
    pub liquidity_ppm: u32,
    /// Part of the reserve value paid for burned tokens.
    pub redemption_ppm: u32,
    /// Part of the reserve that redemptions may take out during one Reward Window. 0 means no limit.
    pub redeem_limit_ppm: u32,
    /// `PAUSE_*` bits. Unstaking, claiming and collecting can never be paused.
    pub paused: u8,
}

impl Settings {
    pub fn total_ppm(&self) -> u32 {
        self.stakers_ppm.saturating_add(self.reserve_ppm).saturating_add(self.team_ppm).saturating_add(self.liquidity_ppm)
    }
}

#[account]
#[derive(InitSpace)]
pub struct Config {
    pub mint: Pubkey,
    pub authority: Pubkey,
    pub pending_authority: Pubkey,
    pub settings: Settings,
    /// Supply that "total burned" is counted from.
    pub genesis_supply: u64,
    /// The window that `redeem_base` and `redeemed` belong to.
    pub redeem_window: u32,
    /// Reserve when the first redemption of that window came in.
    pub redeem_base: u64,
    pub redeemed: u64,
    pub bump: u8,
    pub reserve_bump: u8,
    pub rewards_bump: u8,
    pub fees_bump: u8,
}

#[account]
#[derive(InitSpace)]
pub struct Pool {
    pub mint: Pubkey,
    /// Unix time divided by `WINDOW_SECONDS`.
    pub window: u32,
    /// Lamports earned by one token unit since the start, times 2^64.
    pub acc: u128,
    /// Stake that earns in `window`.
    pub active: u64,
    /// Stake added during `window`. It earns from the next one.
    pub pending: u64,
    /// Stakers' lamports collected during `window`.
    pub window_lamports: u64,
    pub total_shared: u64,
    pub total_claimed: u64,
    pub bump: u8,
}

/// Header of the list of closed windows. The records follow it as raw bytes, oldest first.
/// Only windows that shared SOL or took in new stake have a record.
#[account]
#[derive(InitSpace)]
pub struct WindowLog {
    pub mint: Pubkey,
    pub count: u32,
    pub bump: u8,
}

pub const LOG_HEADER: usize = 8 + WindowLog::INIT_SPACE;
/// window u32, active u64, shared u64, acc u128, little endian.
pub const RECORD: usize = 36;

#[derive(AnchorSerialize, AnchorDeserialize, InitSpace, Clone, Copy, Default)]
pub struct Lot {
    pub amount: u64,
    pub window: u32,
}

#[account]
#[derive(InitSpace)]
pub struct Stake {
    pub mint: Pubkey,
    pub owner: Pubkey,
    /// Everything that earns, the locked part included.
    pub active: u64,
    /// `Pool::acc` up to which `active` has been paid into `owed`.
    pub acc: u128,
    /// Staked in the running window: does not earn yet.
    pub pending: Lot,
    /// Staked in the window before: earns, but cannot leave before the running window ends.
    pub locked: Lot,
    pub owed: u64,
    pub earned: u64,
    pub bump: u8,
}

#[event]
pub struct Traded {
    pub mint: Pubkey,
    pub user: Pubkey,
    /// 0 buy, 1 sell
    pub side: u8,
    pub volume: u64,
    pub fee: u64,
}
#[event]
pub struct Collected {
    pub mint: Pubkey,
    pub by: Pubkey,
    pub total: u64,
    pub to_reserve: u64,
    pub to_stakers: u64,
    pub window: u32,
}
#[event]
pub struct Staked {
    pub mint: Pubkey,
    pub user: Pubkey,
    pub amount: u64,
    pub window: u32,
}
#[event]
pub struct Unstaked {
    pub mint: Pubkey,
    pub user: Pubkey,
    pub amount: u64,
    pub window: u32,
}
#[event]
pub struct Claimed {
    pub mint: Pubkey,
    pub user: Pubkey,
    pub lamports: u64,
    pub window: u32,
}
#[event]
pub struct Redeemed {
    pub mint: Pubkey,
    pub user: Pubkey,
    pub burned: u64,
    pub lamports: u64,
}

#[error_code]
pub enum Est8Error {
    #[msg("Only the upgrade authority of this program can do this")]
    NotUpgradeAuthority,
    #[msg("Only the authority can do this")]
    NotAuthority,
    #[msg("The mint still has a mint or freeze authority, or an extension that is not allowed")]
    MintNotAllowed,
    #[msg("A rate is outside its limit")]
    BadSettings,
    #[msg("This action is paused")]
    Paused,
    #[msg("The amount is zero or too small")]
    ZeroAmount,
    #[msg("There is nothing to collect or claim")]
    NothingAvailable,
    #[msg("More than the unlocked stake")]
    StillLocked,
    #[msg("The payout is below the minimum")]
    BelowMinimum,
    #[msg("The redemption limit of this window is reached")]
    RedeemLimit,
    #[msg("Wrong account")]
    WrongAccount,
    #[msg("Arithmetic overflow")]
    Overflow,
}

//! Est8 keeps a SOL reserve for one existing token.
//!
//! - Trades sent from the Est8 app pay a fee in SOL into the fee vault (`pay_fee`).
//! - Anyone can split the fee vault between the reserve, the stakers, the team and liquidity (`collect_fees`).
//! - Stakers share their part per Reward Window of eight hours (`stake`, `unstake`, `claim`).
//! - Burning tokens pays out a part of the reserve (`redeem`). Nothing else takes SOL out of the reserve, the authority included.
use anchor_lang::{prelude::*, system_program};
use anchor_spl::token_interface::{self, Mint, TokenAccount, TokenInterface};

pub mod rewards;
pub mod state;
use rewards::{roll, settle, window_at};
use state::*;

declare_id!("3HTjMWTRWuYZUY7YWXWrGSAVqkszk4SXdu4iqwdQESTZ");

/// `seeds` are those of the paying vault, or empty when the payer signed the transaction.
fn pay<'info>(system: &Pubkey, from: AccountInfo<'info>, to: AccountInfo<'info>, lamports: u64, seeds: &[&[u8]]) -> Result<()> {
    let signers = [seeds];
    let signers: &[&[&[u8]]] = if seeds.is_empty() { &[] } else { &signers };
    system_program::transfer(CpiContext::new_with_signer(*system, system_program::Transfer { from, to }, signers), lamports)
}

/// What a vault holds above the rent of an empty account.
fn available(vault: &AccountInfo) -> Result<u64> {
    Ok(vault.lamports().saturating_sub(Rent::get()?.minimum_balance(0)))
}

fn part(amount: u64, numerator: u64, denominator: u64) -> Result<u64> {
    require!(denominator > 0, Est8Error::ZeroAmount);
    u64::try_from(amount as u128 * numerator as u128 / denominator as u128).map_err(|_| error!(Est8Error::Overflow))
}

fn check_settings(s: &Settings) -> Result<()> {
    require!(s.total_ppm() > 0 && s.total_ppm() <= MAX_TOTAL_FEE_PPM, Est8Error::BadSettings);
    require!((MIN_REDEMPTION_PPM..=PPM as u32).contains(&s.redemption_ppm), Est8Error::BadSettings);
    require!(s.redeem_limit_ppm <= PPM as u32, Est8Error::BadSettings);
    require!(s.paused <= PAUSE_TRADE | PAUSE_STAKE | PAUSE_REDEEM, Est8Error::BadSettings);
    require!(s.team != Pubkey::default() && s.liquidity != Pubkey::default(), Est8Error::BadSettings);
    Ok(())
}

/// Supply has to be final, and no extension may move, freeze or tax tokens. Metadata and group extensions are fine.
fn check_mint(mint: &InterfaceAccount<Mint>) -> Result<()> {
    require!(mint.mint_authority.is_none() && mint.freeze_authority.is_none() && mint.supply > 0, Est8Error::MintNotAllowed);
    let info = mint.to_account_info();
    let data = info.try_borrow_data()?;
    let mut at = 166;
    while at + 4 <= data.len() {
        let kind = u16::from_le_bytes([data[at], data[at + 1]]);
        let size = u16::from_le_bytes([data[at + 2], data[at + 3]]) as usize;
        if kind == 0 {
            break;
        }
        // Metadata pointer, metadata, group pointer, group, member pointer, member.
        require!((18..=23).contains(&kind), Est8Error::MintNotAllowed);
        at += 4 + size;
    }
    Ok(())
}

#[program]
pub mod est8 {
    use super::*;

    pub fn initialize(ctx: Context<Initialize>, settings: Settings, genesis_supply: u64) -> Result<()> {
        check_settings(&settings)?;
        check_mint(&ctx.accounts.mint)?;
        require!(genesis_supply >= ctx.accounts.mint.supply, Est8Error::BadSettings);
        let a = &mut *ctx.accounts;
        a.config.set_inner(Config {
            mint: a.mint.key(),
            authority: a.authority.key(),
            pending_authority: Pubkey::default(),
            settings,
            genesis_supply,
            redeem_window: 0,
            redeem_base: 0,
            redeemed: 0,
            bump: ctx.bumps.config,
            reserve_bump: ctx.bumps.reserve,
            rewards_bump: ctx.bumps.rewards,
            fees_bump: ctx.bumps.fees,
        });
        a.pool.mint = a.mint.key();
        a.pool.window = window_at(Clock::get()?.unix_timestamp)?;
        a.pool.bump = ctx.bumps.pool;
        a.log.mint = a.mint.key();
        a.log.bump = ctx.bumps.log;
        // The vaults hold no data, so they only exist while they keep the rent of an empty account.
        let rent = Rent::get()?.minimum_balance(0);
        for vault in [&a.reserve, &a.rewards, &a.fees] {
            let missing = rent.saturating_sub(vault.lamports());
            if missing > 0 {
                pay(a.system_program.key, a.authority.to_account_info(), vault.to_account_info(), missing, &[])?;
            }
        }
        Ok(())
    }

    pub fn set_settings(ctx: Context<Manage>, settings: Settings) -> Result<()> {
        check_settings(&settings)?;
        ctx.accounts.config.settings = settings;
        Ok(())
    }

    pub fn propose_authority(ctx: Context<Manage>, authority: Pubkey) -> Result<()> {
        ctx.accounts.config.pending_authority = authority;
        Ok(())
    }

    pub fn accept_authority(ctx: Context<AcceptAuthority>) -> Result<()> {
        let config = &mut ctx.accounts.config;
        config.authority = config.pending_authority;
        config.pending_authority = Pubkey::default();
        Ok(())
    }

    /// The fee of one trade. The app puts it into the same transaction as the swap, so both happen or none.
    /// `volume` is the SOL side of the trade in lamports.
    pub fn pay_fee(ctx: Context<PayFee>, side: u8, volume: u64) -> Result<()> {
        let config = &ctx.accounts.config;
        require!(config.settings.paused & PAUSE_TRADE == 0, Est8Error::Paused);
        require!(side <= 1, Est8Error::BadSettings);
        let fee = part(volume, config.settings.total_ppm() as u64, PPM)?;
        require!(fee > 0, Est8Error::ZeroAmount);
        pay(ctx.accounts.system_program.key, ctx.accounts.user.to_account_info(), ctx.accounts.fees.to_account_info(), fee, &[])?;
        let event = Traded { mint: config.mint, user: ctx.accounts.user.key(), side, volume, fee };
        emit_cpi!(event);
        Ok(())
    }

    pub fn collect_fees(ctx: Context<CollectFees>) -> Result<()> {
        let a = &mut *ctx.accounts;
        roll(&mut a.pool, &mut a.log, &a.payer.to_account_info(), a.system_program.key, Clock::get()?.unix_timestamp)?;
        let total = available(&a.fees)?;
        require!(total > 0, Est8Error::NothingAvailable);
        let s = &a.config.settings;
        let whole = s.total_ppm() as u64;
        let to_stakers = part(total, s.stakers_ppm as u64, whole)?;
        let mint = a.config.mint;
        let seeds: &[&[u8]] = &[b"fees", mint.as_ref(), &[a.config.fees_bump]];
        let rent = Rent::get()?.minimum_balance(0);
        let mut left = total - to_stakers;
        pay(a.system_program.key, a.fees.to_account_info(), a.rewards.to_account_info(), to_stakers, seeds)?;
        for (wallet, share) in [(&a.team, s.team_ppm), (&a.liquidity, s.liquidity_ppm)] {
            let amount = part(total, share as u64, whole)?;
            // A wallet that would stay below rent cannot be paid. Its part goes to the reserve, so that nobody can block collecting.
            if amount > 0 && wallet.lamports() + amount >= rent {
                pay(a.system_program.key, a.fees.to_account_info(), wallet.to_account_info(), amount, seeds)?;
                left -= amount;
            }
        }
        // The reserve gets the rest, rounding included.
        pay(a.system_program.key, a.fees.to_account_info(), a.reserve.to_account_info(), left, seeds)?;
        a.pool.window_lamports = a.pool.window_lamports.checked_add(to_stakers).ok_or(Est8Error::Overflow)?;
        let event = Collected { mint, by: a.payer.key(), total, to_reserve: left, to_stakers, window: a.pool.window };
        emit_cpi!(event);
        Ok(())
    }

    /// Closes ended windows without doing anything else. Every other staking instruction does it too.
    pub fn close_window(ctx: Context<CloseWindow>) -> Result<()> {
        let a = &mut *ctx.accounts;
        roll(&mut a.pool, &mut a.log, &a.payer.to_account_info(), a.system_program.key, Clock::get()?.unix_timestamp)
    }

    pub fn stake(ctx: Context<StakeTokens>, amount: u64) -> Result<()> {
        let a = &mut *ctx.accounts;
        require!(a.config.settings.paused & PAUSE_STAKE == 0, Est8Error::Paused);
        require!(amount > 0, Est8Error::ZeroAmount);
        roll(&mut a.pool, &mut a.log, &a.user.to_account_info(), a.system_program.key, Clock::get()?.unix_timestamp)?;
        if a.stake.owner == Pubkey::default() {
            a.stake.mint = a.config.mint;
            a.stake.owner = a.user.key();
            a.stake.acc = a.pool.acc;
            a.stake.bump = ctx.bumps.stake;
        }
        settle(&mut a.stake, &a.pool, &a.log)?;
        token_interface::transfer_checked(
            CpiContext::new(
                a.token_program.key(),
                token_interface::TransferChecked { from: a.user_token.to_account_info(), mint: a.mint.to_account_info(), to: a.stake_vault.to_account_info(), authority: a.user.to_account_info() },
            ),
            amount,
            a.mint.decimals,
        )?;
        let window = a.pool.window;
        a.stake.pending = Lot { amount: a.stake.pending.amount.checked_add(amount).ok_or(Est8Error::Overflow)?, window };
        a.pool.pending = a.pool.pending.checked_add(amount).ok_or(Est8Error::Overflow)?;
        let event = Staked { mint: a.config.mint, user: a.user.key(), amount, window };
        emit_cpi!(event);
        Ok(())
    }

    pub fn unstake(ctx: Context<UnstakeTokens>, amount: u64) -> Result<()> {
        let a = &mut *ctx.accounts;
        require!(amount > 0, Est8Error::ZeroAmount);
        roll(&mut a.pool, &mut a.log, &a.user.to_account_info(), a.system_program.key, Clock::get()?.unix_timestamp)?;
        settle(&mut a.stake, &a.pool, &a.log)?;
        require!(amount <= a.stake.active - a.stake.locked.amount, Est8Error::StillLocked);
        a.stake.active -= amount;
        a.pool.active -= amount;
        let mint = a.config.mint;
        let seeds: &[&[u8]] = &[b"config", mint.as_ref(), &[a.config.bump]];
        token_interface::transfer_checked(
            CpiContext::new_with_signer(
                a.token_program.key(),
                token_interface::TransferChecked { from: a.stake_vault.to_account_info(), mint: a.mint.to_account_info(), to: a.user_token.to_account_info(), authority: a.config.to_account_info() },
                &[seeds],
            ),
            amount,
            a.mint.decimals,
        )?;
        let event = Unstaked { mint, user: a.user.key(), amount, window: a.pool.window };
        emit_cpi!(event);
        Ok(())
    }

    pub fn claim(ctx: Context<Claim>) -> Result<()> {
        let a = &mut *ctx.accounts;
        roll(&mut a.pool, &mut a.log, &a.user.to_account_info(), a.system_program.key, Clock::get()?.unix_timestamp)?;
        settle(&mut a.stake, &a.pool, &a.log)?;
        let lamports = a.stake.owed;
        require!(lamports > 0, Est8Error::NothingAvailable);
        a.stake.owed = 0;
        a.pool.total_claimed = a.pool.total_claimed.checked_add(lamports).ok_or(Est8Error::Overflow)?;
        let mint = a.config.mint;
        pay(a.system_program.key, a.rewards.to_account_info(), a.user.to_account_info(), lamports, &[b"rewards", mint.as_ref(), &[a.config.rewards_bump]])?;
        let event = Claimed { mint, user: a.user.key(), lamports, window: a.pool.window };
        emit_cpi!(event);
        Ok(())
    }

    /// Burns tokens and pays their part of the reserve times the redemption rate, in one step.
    pub fn redeem(ctx: Context<Redeem>, amount: u64, minimum_out: u64) -> Result<()> {
        let a = &mut *ctx.accounts;
        let s = a.config.settings;
        require!(s.paused & PAUSE_REDEEM == 0, Est8Error::Paused);
        let reserve = available(&a.reserve)?;
        // The supply before the burn.
        let value = part(amount, reserve, a.mint.supply)?;
        let lamports = part(value, s.redemption_ppm as u64, PPM)?;
        require!(lamports > 0, Est8Error::ZeroAmount);
        require!(lamports >= minimum_out, Est8Error::BelowMinimum);
        if s.redeem_limit_ppm > 0 {
            let window = window_at(Clock::get()?.unix_timestamp)?;
            if a.config.redeem_window != window {
                a.config.redeem_window = window;
                a.config.redeem_base = reserve;
                a.config.redeemed = 0;
            }
            let redeemed = a.config.redeemed.checked_add(lamports).ok_or(Est8Error::Overflow)?;
            require!(redeemed <= part(a.config.redeem_base, s.redeem_limit_ppm as u64, PPM)?, Est8Error::RedeemLimit);
            a.config.redeemed = redeemed;
        }
        token_interface::burn(
            CpiContext::new(a.token_program.key(), token_interface::Burn { mint: a.mint.to_account_info(), from: a.user_token.to_account_info(), authority: a.user.to_account_info() }),
            amount,
        )?;
        let mint = a.config.mint;
        pay(a.system_program.key, a.reserve.to_account_info(), a.user.to_account_info(), lamports, &[b"reserve", mint.as_ref(), &[a.config.reserve_bump]])?;
        let event = Redeemed { mint, user: a.user.key(), burned: amount, lamports };
        emit_cpi!(event);
        Ok(())
    }
}

#[derive(Accounts)]
pub struct Initialize<'info> {
    #[account(mut)]
    pub authority: Signer<'info>,
    pub mint: Box<InterfaceAccount<'info, Mint>>,
    #[account(init, payer = authority, space = 8 + Config::INIT_SPACE, seeds = [b"config", mint.key().as_ref()], bump)]
    pub config: Box<Account<'info, Config>>,
    #[account(init, payer = authority, space = 8 + Pool::INIT_SPACE, seeds = [b"pool", mint.key().as_ref()], bump)]
    pub pool: Box<Account<'info, Pool>>,
    #[account(init, payer = authority, space = LOG_HEADER, seeds = [b"log", mint.key().as_ref()], bump)]
    pub log: Box<Account<'info, WindowLog>>,
    #[account(init, payer = authority, token::mint = mint, token::authority = config, token::token_program = token_program, seeds = [b"stake_vault", mint.key().as_ref()], bump)]
    pub stake_vault: Box<InterfaceAccount<'info, TokenAccount>>,
    #[account(mut, seeds = [b"reserve", mint.key().as_ref()], bump)]
    pub reserve: SystemAccount<'info>,
    #[account(mut, seeds = [b"rewards", mint.key().as_ref()], bump)]
    pub rewards: SystemAccount<'info>,
    #[account(mut, seeds = [b"fees", mint.key().as_ref()], bump)]
    pub fees: SystemAccount<'info>,
    #[account(constraint = program.programdata_address()? == Some(program_data.key()) @ Est8Error::WrongAccount)]
    pub program: Program<'info, crate::program::Est8>,
    /// Only the deployer can start the reserve of a mint. Otherwise anyone could do it first, with their own wallets as team.
    #[account(constraint = program_data.upgrade_authority_address == Some(authority.key()) @ Est8Error::NotUpgradeAuthority)]
    pub program_data: Account<'info, ProgramData>,
    pub token_program: Interface<'info, TokenInterface>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct Manage<'info> {
    pub authority: Signer<'info>,
    #[account(mut, has_one = authority @ Est8Error::NotAuthority)]
    pub config: Account<'info, Config>,
}

#[derive(Accounts)]
pub struct AcceptAuthority<'info> {
    pub pending_authority: Signer<'info>,
    #[account(mut, has_one = pending_authority @ Est8Error::NotAuthority)]
    pub config: Account<'info, Config>,
}

#[event_cpi]
#[derive(Accounts)]
pub struct PayFee<'info> {
    #[account(mut)]
    pub user: Signer<'info>,
    pub config: Account<'info, Config>,
    #[account(mut, seeds = [b"fees", config.mint.as_ref()], bump = config.fees_bump)]
    pub fees: SystemAccount<'info>,
    pub system_program: Program<'info, System>,
}

#[event_cpi]
#[derive(Accounts)]
pub struct CollectFees<'info> {
    #[account(mut)]
    pub payer: Signer<'info>,
    pub config: Box<Account<'info, Config>>,
    #[account(mut, seeds = [b"pool", config.mint.as_ref()], bump = pool.bump)]
    pub pool: Box<Account<'info, Pool>>,
    #[account(mut, seeds = [b"log", config.mint.as_ref()], bump = log.bump)]
    pub log: Box<Account<'info, WindowLog>>,
    #[account(mut, seeds = [b"fees", config.mint.as_ref()], bump = config.fees_bump)]
    pub fees: SystemAccount<'info>,
    #[account(mut, seeds = [b"reserve", config.mint.as_ref()], bump = config.reserve_bump)]
    pub reserve: SystemAccount<'info>,
    #[account(mut, seeds = [b"rewards", config.mint.as_ref()], bump = config.rewards_bump)]
    pub rewards: SystemAccount<'info>,
    /// CHECK: only receives SOL, and has to be the wallet in the settings
    #[account(mut, address = config.settings.team)]
    pub team: UncheckedAccount<'info>,
    /// CHECK: only receives SOL, and has to be the wallet in the settings
    #[account(mut, address = config.settings.liquidity)]
    pub liquidity: UncheckedAccount<'info>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct CloseWindow<'info> {
    #[account(mut)]
    pub payer: Signer<'info>,
    #[account(mut, seeds = [b"pool", pool.mint.as_ref()], bump = pool.bump)]
    pub pool: Account<'info, Pool>,
    #[account(mut, seeds = [b"log", pool.mint.as_ref()], bump = log.bump)]
    pub log: Account<'info, WindowLog>,
    pub system_program: Program<'info, System>,
}

#[event_cpi]
#[derive(Accounts)]
pub struct StakeTokens<'info> {
    #[account(mut)]
    pub user: Signer<'info>,
    #[account(has_one = mint)]
    pub config: Box<Account<'info, Config>>,
    pub mint: Box<InterfaceAccount<'info, Mint>>,
    #[account(mut, seeds = [b"pool", mint.key().as_ref()], bump = pool.bump)]
    pub pool: Box<Account<'info, Pool>>,
    #[account(mut, seeds = [b"log", mint.key().as_ref()], bump = log.bump)]
    pub log: Box<Account<'info, WindowLog>>,
    #[account(init_if_needed, payer = user, space = 8 + Stake::INIT_SPACE, seeds = [b"stake", mint.key().as_ref(), user.key().as_ref()], bump)]
    pub stake: Box<Account<'info, Stake>>,
    #[account(mut, seeds = [b"stake_vault", mint.key().as_ref()], bump)]
    pub stake_vault: Box<InterfaceAccount<'info, TokenAccount>>,
    #[account(mut, token::mint = mint, token::authority = user, token::token_program = token_program)]
    pub user_token: Box<InterfaceAccount<'info, TokenAccount>>,
    pub token_program: Interface<'info, TokenInterface>,
    pub system_program: Program<'info, System>,
}

#[event_cpi]
#[derive(Accounts)]
pub struct UnstakeTokens<'info> {
    #[account(mut)]
    pub user: Signer<'info>,
    #[account(has_one = mint)]
    pub config: Box<Account<'info, Config>>,
    pub mint: Box<InterfaceAccount<'info, Mint>>,
    #[account(mut, seeds = [b"pool", mint.key().as_ref()], bump = pool.bump)]
    pub pool: Box<Account<'info, Pool>>,
    #[account(mut, seeds = [b"log", mint.key().as_ref()], bump = log.bump)]
    pub log: Box<Account<'info, WindowLog>>,
    #[account(mut, seeds = [b"stake", mint.key().as_ref(), user.key().as_ref()], bump = stake.bump)]
    pub stake: Box<Account<'info, Stake>>,
    #[account(mut, seeds = [b"stake_vault", mint.key().as_ref()], bump)]
    pub stake_vault: Box<InterfaceAccount<'info, TokenAccount>>,
    #[account(mut, token::mint = mint, token::authority = user, token::token_program = token_program)]
    pub user_token: Box<InterfaceAccount<'info, TokenAccount>>,
    pub token_program: Interface<'info, TokenInterface>,
    pub system_program: Program<'info, System>,
}

#[event_cpi]
#[derive(Accounts)]
pub struct Claim<'info> {
    #[account(mut)]
    pub user: Signer<'info>,
    pub config: Box<Account<'info, Config>>,
    #[account(mut, seeds = [b"pool", config.mint.as_ref()], bump = pool.bump)]
    pub pool: Box<Account<'info, Pool>>,
    #[account(mut, seeds = [b"log", config.mint.as_ref()], bump = log.bump)]
    pub log: Box<Account<'info, WindowLog>>,
    #[account(mut, seeds = [b"stake", config.mint.as_ref(), user.key().as_ref()], bump = stake.bump)]
    pub stake: Box<Account<'info, Stake>>,
    #[account(mut, seeds = [b"rewards", config.mint.as_ref()], bump = config.rewards_bump)]
    pub rewards: SystemAccount<'info>,
    pub system_program: Program<'info, System>,
}

#[event_cpi]
#[derive(Accounts)]
pub struct Redeem<'info> {
    #[account(mut)]
    pub user: Signer<'info>,
    #[account(mut, has_one = mint)]
    pub config: Box<Account<'info, Config>>,
    #[account(mut)]
    pub mint: Box<InterfaceAccount<'info, Mint>>,
    #[account(mut, seeds = [b"reserve", mint.key().as_ref()], bump = config.reserve_bump)]
    pub reserve: SystemAccount<'info>,
    #[account(mut, token::mint = mint, token::authority = user, token::token_program = token_program)]
    pub user_token: Box<InterfaceAccount<'info, TokenAccount>>,
    pub token_program: Interface<'info, TokenInterface>,
    pub system_program: Program<'info, System>,
}

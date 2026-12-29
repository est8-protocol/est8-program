//! Reward Windows: closing them and working out what a stake has earned.
use crate::state::*;
use anchor_lang::{prelude::*, system_program};

pub fn window_at(now: i64) -> Result<u32> {
    u32::try_from(now / WINDOW_SECONDS).map_err(|_| error!(Est8Error::Overflow))
}

/// `amount * per_unit / 2^64`, rounded down.
fn earned(amount: u64, per_unit: u128) -> Result<u64> {
    let product = (amount as u128).checked_mul(per_unit).ok_or(Est8Error::Overflow)?;
    u64::try_from(product >> 64).map_err(|_| error!(Est8Error::Overflow))
}

struct Closed {
    window: u32,
    active: u64,
    shared: u64,
    acc: u128,
}

fn append<'info>(log: &mut Account<'info, WindowLog>, payer: &AccountInfo<'info>, system: &Pubkey, closed: &Closed) -> Result<()> {
    let info = log.to_account_info();
    let start = LOG_HEADER + log.count as usize * RECORD;
    let size = start + RECORD;
    if info.data_len() < size {
        let missing = Rent::get()?.minimum_balance(size).saturating_sub(info.lamports());
        if missing > 0 {
            system_program::transfer(CpiContext::new(*system, system_program::Transfer { from: payer.clone(), to: info.clone() }), missing)?;
        }
        info.resize(size)?;
    }
    let mut data = info.try_borrow_mut_data()?;
    let record = &mut data[start..size];
    record[0..4].copy_from_slice(&closed.window.to_le_bytes());
    record[4..12].copy_from_slice(&closed.active.to_le_bytes());
    record[12..20].copy_from_slice(&closed.shared.to_le_bytes());
    record[20..36].copy_from_slice(&closed.acc.to_le_bytes());
    log.count += 1;
    Ok(())
}

/// `Pool::acc` at the end of a window that took in new stake.
fn acc_after(log: &Account<WindowLog>, window: u32) -> Result<u128> {
    let info = log.to_account_info();
    let data = info.try_borrow_data()?;
    let at = |i: usize| LOG_HEADER + i * RECORD;
    let (mut low, mut high) = (0usize, log.count as usize);
    while low < high {
        let middle = (low + high) / 2;
        let start = at(middle);
        let found = u32::from_le_bytes(data[start..start + 4].try_into().unwrap());
        if found == window {
            return Ok(u128::from_le_bytes(data[start + 20..start + 36].try_into().unwrap()));
        }
        if found < window {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    err!(Est8Error::WrongAccount)
}

/// Closes every window that has ended. Windows in which nothing could change are skipped in one step,
/// so this ends after two rounds at most, however long nobody came by.
pub fn roll<'info>(pool: &mut Account<'info, Pool>, log: &mut Account<'info, WindowLog>, payer: &AccountInfo<'info>, system: &Pubkey, now: i64) -> Result<()> {
    let current = window_at(now)?;
    while pool.window < current {
        let shares = pool.active > 0 && pool.window_lamports > 0;
        if !shares && pool.pending == 0 {
            // Without stakers the collected SOL waits for the next window.
            pool.window = current;
            break;
        }
        let mut closed = Closed { window: pool.window, active: pool.active, shared: 0, acc: pool.acc };
        if shares {
            closed.shared = pool.window_lamports;
            let per_unit = ((closed.shared as u128) << 64) / pool.active as u128;
            closed.acc = pool.acc.checked_add(per_unit).ok_or(Est8Error::Overflow)?;
            pool.acc = closed.acc;
            pool.total_shared = pool.total_shared.checked_add(closed.shared).ok_or(Est8Error::Overflow)?;
            pool.window_lamports = 0;
        }
        append(log, payer, system, &closed)?;
        pool.active = pool.active.checked_add(pool.pending).ok_or(Est8Error::Overflow)?;
        pool.pending = 0;
        pool.window += 1;
    }
    Ok(())
}

/// Moves everything a stake has earned into `owed`. The pool has to be rolled first.
pub fn settle(stake: &mut Stake, pool: &Pool, log: &Account<WindowLog>) -> Result<()> {
    let mut owed = earned(stake.active, pool.acc - stake.acc)?;
    let pending = stake.pending;
    if pending.amount > 0 && pending.window < pool.window {
        owed += earned(pending.amount, pool.acc - acc_after(log, pending.window)?)?;
        stake.active = stake.active.checked_add(pending.amount).ok_or(Est8Error::Overflow)?;
        stake.locked = pending;
        stake.pending = Lot::default();
    }
    if stake.locked.window + 1 < pool.window {
        stake.locked = Lot::default();
    }
    stake.acc = pool.acc;
    stake.owed = stake.owed.checked_add(owed).ok_or(Est8Error::Overflow)?;
    stake.earned = stake.earned.checked_add(owed).ok_or(Est8Error::Overflow)?;
    Ok(())
}

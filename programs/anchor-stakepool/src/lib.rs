use anchor_lang::prelude::*;

mod constants;
mod state;
mod instructions;
use instructions::*;

declare_id!("22222222222222222222222222222222222222222222");

#[program]
pub mod anchor_stakepool {
    use super::*;

    #[instruction(discriminator = 0)]
    pub fn initialize_pool(ctx: Context<InitializePool>, name: String, symbol: String, uri: String) -> Result<()> {
       ctx.accounts.populate_pool_account()?;
       ctx.accounts.initialize_pool_mint_metadata(name, symbol, uri, ctx.bumps.pool_mint_authority)?;
       ctx.accounts.initialize_pool_stake_account(ctx.bumps.pool, ctx.bumps.pool_stake_authority)
    }

    #[instruction(discriminator = 1)]
    pub fn deposit_stake(ctx: Context<DepositStake>) -> Result<()> {
       ctx.accounts.deposit(ctx.bumps.pool_stake_authority, ctx.bumps.pool_mint_authority)
    }

    #[instruction(discriminator = 2)]
    pub fn withdraw_stake(ctx: Context<WithdrawStake>, token_amount: u64) -> Result<()> {
       ctx.accounts.withdraw(ctx.bumps.pool_stake_authority, token_amount)
    }
}

#[error_code]
pub enum ErrorCode {
    #[msg("Invalid pool stake state")]
    InvalidPoolStakeState,
    #[msg("Invalid user stake state")]
    InvalidUserStakeState,
    #[msg("User stake must be delegated to the same validator as the pool")]
    InvalidStakeValidator,
    #[msg("Invalid deposit source")]
    InvalidDepositSource,
    #[msg("Arithmetic overflow")]
    ArithmeticOverflow,
    #[msg("Deposit amount too small")]
    DepositTooSmall,
    #[msg("Withdrawal amount too small")]
    WithdrawalTooSmall,
    #[msg("Withdrawal amount too large")]
    WithdrawalTooLarge,
    #[msg("Invalid withdraw destination")]
    InvalidWithdrawDestination,
}

pub fn calculate_deposit_amount(
    pre_token_supply: u64,
    pre_pool_stake: u64,
    user_stake_to_deposit: u64,
) -> Option<u64> {
    if pre_pool_stake == 0 || pre_token_supply == 0 {
        // First deposit: 1:1
        Some(user_stake_to_deposit)
    } else {
        // tokens = stake * supply / pool_stake
        (user_stake_to_deposit as u128)
            .checked_mul(pre_token_supply as u128)?
            .checked_div(pre_pool_stake as u128)?
            .try_into()
            .ok()
    }
}

pub fn calculate_withdraw_amount(
    pre_token_supply: u64,
    pre_pool_stake: u64,
    user_tokens_to_burn: u64,
) -> Option<u64> {
    let numerator = (user_tokens_to_burn as u128).checked_mul(pre_pool_stake as u128)?;
    let denominator = pre_token_supply as u128;
    
    if numerator < denominator || denominator == 0 {
        // Rounding protection: if you'd get less than 1 lamport, get 0
        Some(0)
    } else {
        u64::try_from(numerator.checked_div(denominator)?).ok()
    }
}
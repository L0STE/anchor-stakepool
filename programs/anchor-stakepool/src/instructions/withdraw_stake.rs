use anchor_lang::prelude::*;
use anchor_lang::solana_program::program::invoke_signed;
use anchor_lang::solana_program::sysvar::rent::Rent;
use anchor_lang::system_program::{allocate, assign, transfer, Allocate, Assign, Transfer};
use anchor_spl::token::{Mint, Token, TokenAccount, burn, Burn};
use solana_stake_interface::state::StakeStateV2;

use crate::state::StakePool;
use crate::constants::*;
use crate::ErrorCode;

#[derive(Accounts)]
pub struct WithdrawStake<'info> {
    #[account(mut)]
    pub payer: Signer<'info>,
    #[account(
        seeds = [POOL_SEED, pool.vote_account_address.as_ref()],
        bump,
    )]
    pub pool: Account<'info, StakePool>,
    #[account(
        mut,
        seeds = [STAKE_SEED, pool.key().as_ref()],
        bump,
    )]
    /// CHECK: this account is checked by the address constraint
    pub pool_stake: UncheckedAccount<'info>,
    #[account(
        mut,
        seeds = [MINT_SEED, pool.key().as_ref()],
        bump,
    )]
    pub pool_mint: Account<'info, Mint>,
    #[account(
        seeds = [STAKE_AUTHORITY_SEED, pool.key().as_ref()],
        bump,
    )]
    /// CHECK: this account is checked by the address constraint
    pub pool_stake_authority: UncheckedAccount<'info>,
    #[account(
        seeds = [MINT_AUTHORITY_SEED, pool.key().as_ref()],
        bump,
    )]
    /// CHECK: this account is checked by the address constraint
    pub pool_mint_authority: UncheckedAccount<'info>,
    #[account(mut)]
    /// CHECK: User's stake account to receive the split stake (must be a signer for allocate/assign)
    pub user_stake: Signer<'info>,
    /// The authority that will own the withdrawn stake
    pub user_stake_authority: SystemAccount<'info>,
    #[account(
        mut,
        token::mint = pool_mint,
        token::authority = user_token_authority,
    )]
    pub user_token_account: Account<'info, TokenAccount>,
    /// Authority that can burn tokens from user_token_account
    pub user_token_authority: Signer<'info>,
    pub clock_sysvar: Sysvar<'info, Clock>,
    pub system_program: Program<'info, System>,
    pub token_program: Program<'info, Token>,
    #[account(address = solana_stake_interface::program::ID)]
    /// CHECK: this account is checked by the address constraint
    pub stake_program: UncheckedAccount<'info>,
}

impl<'info> WithdrawStake<'info> {
    pub fn withdraw(
        &mut self,
        stake_authority_bump: u8,
        token_amount: u64,
    ) -> Result<()> {
        let pool_key = self.pool.key();

        // Seeds for the pool_stake_authority PDA
        let stake_authority_bump_slice = &[stake_authority_bump];
        let stake_authority_seeds: &[&[u8]] = &[STAKE_AUTHORITY_SEED, pool_key.as_ref(), stake_authority_bump_slice];

        // Safety check: user can't use pool_stake as destination
        require!(
            self.user_stake.key() != self.pool_stake.key(),
            ErrorCode::InvalidWithdrawDestination
        );

        // Get the pool stake state
        let minimum_pool_balance = std::cmp::max(
            solana_stake_interface::tools::get_minimum_delegation()?,
            1_000_000_000,
        );

        let pool_stake_state = StakeStateV2::try_from_slice(&self.pool_stake.data.borrow())?;
        let pool_stake_info = pool_stake_state.stake().ok_or(ErrorCode::InvalidPoolStakeState)?;

        // Available stake = delegation - minimum_pool_balance (locked)
        let pre_pool_stake = pool_stake_info.delegation.stake
            .saturating_sub(minimum_pool_balance);

        let token_supply = self.pool_mint.supply;

        // Calculate stake to withdraw: stake = tokens * pool_stake / token_supply
        let withdraw_stake = crate::calculate_withdraw_amount(
            token_supply,
            pre_pool_stake,
            token_amount,
        ).ok_or(ErrorCode::ArithmeticOverflow)?;

        // Validations
        require!(withdraw_stake > 0, ErrorCode::WithdrawalTooSmall);
        require!(withdraw_stake <= pre_pool_stake, ErrorCode::WithdrawalTooLarge);
        // Can't drain the pool entirely
        require!(
            withdraw_stake != self.pool_stake.lamports(),
            ErrorCode::WithdrawalTooLarge
        );

        // Step 1: Burn user's tokens
        burn(
            CpiContext::new(
                self.token_program.to_account_info(),
                Burn {
                    mint: self.pool_mint.to_account_info(),
                    from: self.user_token_account.to_account_info(),
                    authority: self.user_token_authority.to_account_info(),
                },
            ),
            token_amount,
        )?;

        // Step 2: Initialize destination stake account (allocate + assign)
        let stake_account_size = solana_stake_interface::state::StakeStateV2::size_of() as u64;

        allocate(
            CpiContext::new(
                self.system_program.to_account_info(),
                Allocate {
                    account_to_allocate: self.user_stake.to_account_info(),
                },
            ),
            stake_account_size,
        )?;

        assign(
            CpiContext::new(
                self.system_program.to_account_info(),
                Assign {
                    account_to_assign: self.user_stake.to_account_info(),
                },
            ),
            self.stake_program.key,
        )?;

        // Transfer rent to destination stake account
        let stake_rent = Rent::get()?.minimum_balance(stake_account_size as usize);
        transfer(
            CpiContext::new(
                self.system_program.to_account_info(),
                Transfer {
                    from: self.payer.to_account_info(),
                    to: self.user_stake.to_account_info(),
                },
            ),
            stake_rent,
        )?;

        // Step 3: Split stake from pool_stake to user_stake
        let split_ix = solana_stake_interface::instruction::split(
            &self.pool_stake.key(),
            &self.pool_stake_authority.key(),
            withdraw_stake,
            &self.user_stake.key(),
        )[2].clone(); // split instruction is at index 2

        invoke_signed(
            &split_ix,
            &[
                self.pool_stake.to_account_info(),
                self.user_stake.to_account_info(),
                self.pool_stake_authority.to_account_info(),
            ],
            &[stake_authority_seeds],
        )?;

        // Step 4: Authorize user as staker
        let authorize_staker_ix = solana_stake_interface::instruction::authorize(
            &self.user_stake.key(),
            &self.pool_stake_authority.key(),
            &self.user_stake_authority.key(),
            solana_stake_interface::state::StakeAuthorize::Staker,
            None,
        );

        invoke_signed(
            &authorize_staker_ix,
            &[
                self.user_stake.to_account_info(),
                self.clock_sysvar.to_account_info(),
                self.pool_stake_authority.to_account_info(),
            ],
            &[stake_authority_seeds],
        )?;

        // Step 5: Authorize user as withdrawer
        let authorize_withdrawer_ix = solana_stake_interface::instruction::authorize(
            &self.user_stake.key(),
            &self.pool_stake_authority.key(),
            &self.user_stake_authority.key(),
            solana_stake_interface::state::StakeAuthorize::Withdrawer,
            None,
        );

        invoke_signed(
            &authorize_withdrawer_ix,
            &[
                self.user_stake.to_account_info(),
                self.clock_sysvar.to_account_info(),
                self.pool_stake_authority.to_account_info(),
            ],
            &[stake_authority_seeds],
        )?;

        Ok(())
    }
}

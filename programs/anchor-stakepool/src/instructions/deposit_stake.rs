use anchor_lang::prelude::*;
use anchor_lang::solana_program::program::{invoke, invoke_signed};
use anchor_spl::token::{Mint, Token, TokenAccount, mint_to, MintTo};
use solana_stake_interface::state::StakeStateV2;

use crate::state::StakePool;
use crate::constants::*;
use crate::ErrorCode;

#[derive(Accounts)]
pub struct DepositStake<'info> {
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
    /// CHECK: this account is checked by our program
    pub user_stake: UncheckedAccount<'info>,
    #[account(mut)]
    pub user_stake_authority: Signer<'info>,
    #[account(
        mut,
        token::mint = pool_mint,
        token::authority = user_stake_authority,
    )]
    pub user_token_account: Account<'info, TokenAccount>,
    pub clock_sysvar: Sysvar<'info, Clock>,
    pub stake_history_sysvar: Sysvar<'info, StakeHistory>,
    pub token_program: Program<'info, Token>,
    #[account(address = solana_stake_interface::program::ID)]
    /// CHECK: this account is checked by the address constraint
    pub stake_program: UncheckedAccount<'info>,
}

impl<'info> DepositStake<'info> {
    pub fn deposit(
        &mut self,
        stake_authority_bump: u8,
        mint_authority_bump: u8,
    ) -> Result<()> {
        let pool_key = self.pool.key();

        // Seeds for the pool_stake_authority PDA (used for merge after authorize)
        let stake_authority_bump_slice = &[stake_authority_bump];
        let stake_authority_seeds: &[&[u8]] = &[STAKE_AUTHORITY_SEED, pool_key.as_ref(), stake_authority_bump_slice];

        // Seeds for the mint_authority PDA (used for minting tokens)
        let mint_bump_slice = &[mint_authority_bump];
        let mint_authority_seeds: &[&[u8]] = &[MINT_AUTHORITY_SEED, pool_key.as_ref(), mint_bump_slice];

        // Get the pre-merge state of the pool stake account
        let minimum_pool_balance = std::cmp::max(
            solana_stake_interface::tools::get_minimum_delegation()?,
            1_000_000_000,
        );

        // Safety check: user can't deposit the pool_stake itself
        require!(
            self.user_stake.key() != self.pool_stake.key(),
            ErrorCode::InvalidDepositSource
        );

        let pool_stake_state = StakeStateV2::try_from_slice(&self.pool_stake.data.borrow())?;
        let pool_stake_info = pool_stake_state.stake().ok_or(ErrorCode::InvalidPoolStakeState)?;
        let pool_meta = pool_stake_state.meta().ok_or(ErrorCode::InvalidPoolStakeState)?;

        // Validate user stake is delegated to the same validator as the pool
        let user_stake_state = StakeStateV2::try_from_slice(&self.user_stake.data.borrow())?;
        let user_stake_info = user_stake_state.stake().ok_or(ErrorCode::InvalidUserStakeState)?;

        require!(
            user_stake_info.delegation.voter_pubkey == pool_stake_info.delegation.voter_pubkey,
            ErrorCode::InvalidStakeValidator
        );

        let pre_pool_stake = pool_stake_info.delegation.stake
            .saturating_sub(minimum_pool_balance);

        // Track pool's existing excess lamports before merge
        let pre_pool_excess_lamports = self.pool_stake.lamports()
            .checked_sub(pool_stake_info.delegation.stake)
            .and_then(|v| v.checked_sub(pool_meta.rent_exempt_reserve))
            .unwrap_or(0);

        // Step 1: Authorize user stake to pool_stake_authority (user signs)
        let authorize_staker_ix = solana_stake_interface::instruction::authorize(
            &self.user_stake.key(),
            &self.user_stake_authority.key(),
            &self.pool_stake_authority.key(),
            solana_stake_interface::state::StakeAuthorize::Staker,
            None,
        );

        invoke(
            &authorize_staker_ix,
            &[
                self.user_stake.to_account_info(),
                self.clock_sysvar.to_account_info(),
                self.user_stake_authority.to_account_info(),
            ],
        )?;

        let authorize_withdrawer_ix = solana_stake_interface::instruction::authorize(
            &self.user_stake.key(),
            &self.user_stake_authority.key(),
            &self.pool_stake_authority.key(),
            solana_stake_interface::state::StakeAuthorize::Withdrawer,
            None,
        );

        invoke(
            &authorize_withdrawer_ix,
            &[
                self.user_stake.to_account_info(),
                self.clock_sysvar.to_account_info(),
                self.user_stake_authority.to_account_info(),
            ],
        )?;

        // Step 2: Merge user stake into pool (pool_stake_authority signs as it now owns both)
        let merge_ix = solana_stake_interface::instruction::merge(
            &self.pool_stake.key(),
            &self.user_stake.key(),
            &self.pool_stake_authority.key(),
        )[0].clone();

        invoke_signed(
            &merge_ix,
            &[
                self.pool_stake.to_account_info(),
                self.user_stake.to_account_info(),
                self.clock_sysvar.to_account_info(),
                self.stake_history_sysvar.to_account_info(),
                self.pool_stake_authority.to_account_info(),
            ],
            &[stake_authority_seeds],
        )?;

        // Calculate tokens to mint based on stake added
        let post_pool_stake_state = StakeStateV2::try_from_slice(&self.pool_stake.data.borrow())?;
        let post_pool_stake_info = post_pool_stake_state.stake().ok_or(ErrorCode::InvalidPoolStakeState)?;
        let post_pool_meta = post_pool_stake_state.meta().ok_or(ErrorCode::InvalidPoolStakeState)?;

        let post_pool_stake = post_pool_stake_info.delegation.stake
            .saturating_sub(minimum_pool_balance);

        let stake_added = post_pool_stake.saturating_sub(pre_pool_stake);

        let token_supply = self.pool_mint.supply;

        let tokens_to_mint = crate::calculate_deposit_amount(
            token_supply,
            pre_pool_stake,
            stake_added,
        ).ok_or(ErrorCode::ArithmeticOverflow)?;

        require!(tokens_to_mint > 0, ErrorCode::DepositTooSmall);

        // Mint tokens to user
        mint_to(
            CpiContext::new_with_signer(
                self.token_program.to_account_info(),
                MintTo {
                    mint: self.pool_mint.to_account_info(),
                    to: self.user_token_account.to_account_info(),
                    authority: self.pool_mint_authority.to_account_info(),
                },
                &[mint_authority_seeds],
            ),
            tokens_to_mint,
        )?;

        // Calculate and return only the user's excess lamports (not pool's pre-existing excess)
        let post_total_excess = self.pool_stake.lamports()
            .checked_sub(post_pool_stake_info.delegation.stake)
            .and_then(|v| v.checked_sub(post_pool_meta.rent_exempt_reserve))
            .unwrap_or(0);

        let user_excess_lamports = post_total_excess.saturating_sub(pre_pool_excess_lamports);

        if user_excess_lamports > 0 {
            let withdraw_ix = solana_stake_interface::instruction::withdraw(
                &self.pool_stake.key(),
                &self.pool_stake_authority.key(),
                &self.user_stake_authority.key(),
                user_excess_lamports,
                None,
            );

            invoke_signed(
                &withdraw_ix,
                &[
                    self.pool_stake.to_account_info(),
                    self.user_stake_authority.to_account_info(),
                    self.clock_sysvar.to_account_info(),
                    self.stake_history_sysvar.to_account_info(),
                    self.pool_stake_authority.to_account_info(),
                ],
                &[stake_authority_seeds],
            )?;
        }

        Ok(())
    }
}
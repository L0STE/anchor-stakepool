use anchor_lang::prelude::program::invoke_signed;
use anchor_lang::prelude::*;
use anchor_lang::system_program::{Allocate, allocate, assign, Assign, transfer, Transfer, create_account, CreateAccount};
use anchor_spl::token::{Mint, Token};
use solana_stake_interface::state::Authorized;
use anchor_spl::metadata::{create_metadata_accounts_v3, CreateMetadataAccountsV3, Metadata, mpl_token_metadata::types::DataV2};

use crate::state::{StakePool, SinglePoolAccountType};
use crate::constants::*;

#[derive(Accounts)]
pub struct InitializePool<'info> {
    #[account(mut)]
    pub payer: Signer<'info>,
    /// CHECK: this account is checked by the stake program
    pub vote_account: UncheckedAccount<'info>,
    #[account(
        init,
        payer = payer,
        space = 8 + 1 + 32,
        seeds = [POOL_SEED, vote_account.key().as_ref()],
        bump,
    )]
    pub pool: Account<'info, StakePool>,
    #[account(
        mut,
        seeds = [STAKE_SEED, pool.key().as_ref()],
        bump,
    )]
    /// CHECK: this accounts will be checked and initialized by our program
    pub pool_stake: UncheckedAccount<'info>,
    #[account(
        init,
        payer = payer,
        mint::decimals = 9,
        mint::authority = pool_mint_authority,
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
    /// CHECK: This is safe because Metaplex does the checks
    pub token_metadata_account: UncheckedAccount<'info>,
    pub rent_sysvar: Sysvar<'info, Rent>,
    pub clock_sysvar: Sysvar<'info, Clock>,
    pub stake_history_sysvar: Sysvar<'info, StakeHistory>,
    #[account(address = solana_stake_interface::config::ID)]
    /// CHECK: this account is checked by the address constraint
    pub stake_config_sysvar: UncheckedAccount<'info>,
    pub system_program: Program<'info, System>,
    pub token_program: Program<'info, Token>,
    #[account(address = solana_stake_interface::program::ID)]
    /// CHECK: this account is checked by the address constraint
    pub stake_program: UncheckedAccount<'info>,
    pub metadata_program: Program<'info, Metadata>,
}

impl<'info> InitializePool<'info> {
    pub fn populate_pool_account(
        &mut self,
    ) -> Result<()> {
        self.pool.set_inner(
            StakePool {
                account_type: SinglePoolAccountType::Pool,
                vote_account_address: self.vote_account.key(),
            }
        );

        Ok(())
    }

    pub fn initialize_pool_mint_metadata(
        &mut self,
        name: String,
        symbol: String,
        uri: String,
        mint_authority_bump: u8,
    ) -> Result<()> {
        let pool_key = self.pool.key();
        let mint_authority_bump_slice = &[mint_authority_bump];
        let mint_authority_seeds: &[&[u8]] = &[MINT_AUTHORITY_SEED, pool_key.as_ref(), mint_authority_bump_slice];

        create_metadata_accounts_v3(
            CpiContext::new_with_signer(
                self.metadata_program.to_account_info(),
                CreateMetadataAccountsV3 {
                    metadata: self.token_metadata_account.to_account_info(),
                    mint: self.pool_mint.to_account_info(),
                    mint_authority: self.pool_mint_authority.to_account_info(),
                    payer: self.payer.to_account_info(),
                    update_authority: self.pool_mint_authority.to_account_info(),
                    system_program: self.system_program.to_account_info(),
                    rent: self.rent_sysvar.to_account_info(),
                }, 
                &[mint_authority_seeds]
            ), DataV2 {
                name,
                symbol,
                uri,
                seller_fee_basis_points: 0,
                creators: None,
                collection: None,
                uses: None,
            }, 
            true, 
            true, 
            None
        )
    }

    pub fn initialize_pool_stake_account(
        &mut self,
        stake_bump: u8,
        authority_bump: u8,
    ) -> Result<()> {
        let pool_key = self.pool.key();

        // Seeds for the pool_stake PDA (used for allocate/assign/create_account)
        let stake_bump_slice = &[stake_bump];
        let stake_seeds: &[&[u8]] = &[STAKE_SEED, pool_key.as_ref(), stake_bump_slice];

        // Seeds for the pool_stake_authority PDA (used for initialize_checked/delegate_stake)
        let authority_bump_slice = &[authority_bump];
        let authority_seeds: &[&[u8]] = &[STAKE_AUTHORITY_SEED, pool_key.as_ref(), authority_bump_slice];
        
        // Get the size of the stake state and the minimum delegation required for the stake account
        let size = solana_stake_interface::state::StakeStateV2::size_of();
        let minimum_delegation = solana_stake_interface::tools::get_minimum_delegation()?
            .max(1_000_000_000);
        let rent = self.rent_sysvar.minimum_balance(size) + minimum_delegation;

        // Create the pool_stake account
        if self.pool_stake.lamports() > 0 {
            allocate(
                CpiContext::new_with_signer(
                        self.system_program.to_account_info(), 
                        Allocate {
                            account_to_allocate: self.pool_stake.to_account_info(),
                        }, 
                        &[stake_seeds]
                    ), 
                size as u64
            )?;

            assign(
                CpiContext::new_with_signer(
                    self.system_program.to_account_info(), 
                    Assign {
                        account_to_assign: self.pool_stake.to_account_info(),
                    },
                    &[stake_seeds]
                ),
                self.stake_program.key,
            )?;

            if self.pool_stake.lamports() < rent {
                transfer(
                    CpiContext::new(
                        self.system_program.to_account_info(), 
                        Transfer {
                            from: self.payer.to_account_info(),
                            to: self.pool_stake.to_account_info(),
                        },
                    ),
                    rent - self.pool_stake.lamports(),
                )?;
            }
        } else {
            create_account(
                CpiContext::new_with_signer(
                    self.system_program.to_account_info(), 
                    CreateAccount {
                        from: self.payer.to_account_info(),
                        to: self.pool_stake.to_account_info(),
                    },
                    &[stake_seeds]
                ),
                rent,
                size as u64,
                self.stake_program.key,
            )?;
        }   


        // Initialize the pool stake account
        let initialize_ix = solana_stake_interface::instruction::initialize_checked(
            &self.pool_stake.key(), 
            &Authorized {
                staker: self.pool_stake_authority.key(),
                withdrawer: self.pool_stake_authority.key(),
            },
        );

        invoke_signed(
            &initialize_ix, 
            &[
                self.pool_stake.to_account_info(),
                self.rent_sysvar.to_account_info(),
                self.pool_stake_authority.to_account_info(),
            ], 
            &[authority_seeds]
        )?;

        // Delegate Stake to the validator vote account
        let delegate_ix = solana_stake_interface::instruction::delegate_stake(
            &self.pool_stake.key(),
            &self.pool_stake_authority.key(),
            &self.vote_account.key(),
        );

        invoke_signed(
            &delegate_ix, 
            &[
                self.pool_stake.to_account_info(),
                self.vote_account.to_account_info(),
                self.clock_sysvar.to_account_info(),
                self.stake_history_sysvar.to_account_info(),
                self.stake_config_sysvar.to_account_info(),
                self.pool_stake_authority.to_account_info(),
            ], 
            &[authority_seeds]
        )?;

        Ok(())
    }
}
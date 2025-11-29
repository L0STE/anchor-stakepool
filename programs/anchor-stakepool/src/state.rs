use anchor_lang::prelude::*;

#[derive(AnchorSerialize, AnchorDeserialize, Debug, Clone, PartialEq)]
pub enum SinglePoolAccountType {
    /// Uninitialized account
    Uninitialized,
    /// Main pool account
    Pool,
}

#[account(discriminator = 1)]
pub struct StakePool { 
    /// Pool account type, reserved for future compatibility
    pub account_type: SinglePoolAccountType,
    /// The vote account this pool is mapped to
    pub vote_account_address: Pubkey,
}
//! # burn-amm — Burn-Gated AMM Redemption Vault
//!
//! A high-performance redemption vault protocol leveraging *instruction
//! introspection* to enforce an atomic **burn-before-payout** invariant,
//! where the burn and payout execute as **discrete instructions** within
//! a single transaction.
//!
//! ## Protocol Flow
//!
//!   * `initialize_pool` — provisions the pool PDA, a protocol-owned
//!     redeemable (LP) mint, and an asset vault (ATA under pool authority).
//!   * `deposit` — escrows `amount` of the underlying asset into the vault
//!     and mints an equivalent quantity of redeemable tokens (1:1 parity).
//!   * `payout` — releases `amount` of the underlying asset, contingent on
//!     verified introspection of an immediately-preceding SPL-Token `Burn`
//!     (or `BurnChecked`) instruction matching the redeemable mint, caller
//!     identity, and exact settlement quantity.
//!
//! ## Transaction Structure
//!
//! ```text
//! ix[0] = spl_token::burn(redeemable_mint, amount)   <- user-initiated burn
//! ix[1] = payout(amount)                             <- introspects ix[0]
//! ```
//!
//! The 1:1 burn-to-payout coupling guarantees that no asset withdrawal can
//! exceed the caller's proven redeemable token destruction.

use anchor_lang::prelude::*;
use anchor_lang::solana_program::sysvar::instructions::{
    self as instructions_sysvar, load_current_index_checked, load_instruction_at_checked,
};
use anchor_spl::associated_token::AssociatedToken;
use anchor_spl::token::{self, Mint, MintTo, Token, TokenAccount, Transfer};

declare_id!("Ddx12a2jsnfEeUZ1RcgQYeDcjHtB6sToDwTEuht5tNPU");

/// SPL-Token instruction tag for `Burn`.
const SPL_TOKEN_BURN_TAG: u8 = 8;
/// SPL-Token instruction tag for `BurnChecked`.
const SPL_TOKEN_BURN_CHECKED_TAG: u8 = 15;

#[program]
pub mod burn_amm {
    use super::*;

    /// Create the pool, its redeemable mint, and the asset vault.
    pub fn initialize_pool(ctx: Context<InitializePool>) -> Result<()> {
        ctx.accounts.pool.set_inner(Pool {
            authority: ctx.accounts.authority.key(),
            asset_mint: ctx.accounts.asset_mint.key(),
            redeemable_mint: ctx.accounts.redeemable_mint.key(),
            vault: ctx.accounts.vault.key(),
            bump: ctx.bumps.pool,
        });
        Ok(())
    }

    /// Escrow `amount` of the asset and mint the caller `amount` redeemable
    /// tokens (1:1).
    pub fn deposit(ctx: Context<Deposit>, amount: u64) -> Result<()> {
        require!(amount > 0, AmmError::ZeroAmount);

        // Pull the asset from the user into the vault.
        token::transfer(
            CpiContext::new(
                ctx.accounts.token_program.to_account_info(),
                Transfer {
                    from: ctx.accounts.user_asset.to_account_info(),
                    to: ctx.accounts.vault.to_account_info(),
                    authority: ctx.accounts.user.to_account_info(),
                },
            ),
            amount,
        )?;

        // Mint redeemable tokens to the user (pool PDA is the mint authority).
        let asset_mint = ctx.accounts.pool.asset_mint;
        let signer_seeds: &[&[&[u8]]] =
            &[&[b"pool", asset_mint.as_ref(), &[ctx.accounts.pool.bump]]];
        token::mint_to(
            CpiContext::new_with_signer(
                ctx.accounts.token_program.to_account_info(),
                MintTo {
                    mint: ctx.accounts.redeemable_mint.to_account_info(),
                    to: ctx.accounts.user_redeemable.to_account_info(),
                    authority: ctx.accounts.pool.to_account_info(),
                },
                signer_seeds,
            ),
            amount,
        )?;
        Ok(())
    }

    /// Release `amount` of the asset to the caller — only if the preceding
    /// instruction burned exactly `amount` of the redeemable mint.
    pub fn payout(ctx: Context<Payout>, amount: u64) -> Result<()> {
        require!(amount > 0, AmmError::ZeroAmount);

        // ---- Introspection: verify the burn that must precede this ix ----
        let ix_sysvar = ctx.accounts.instructions.to_account_info();
        let current_index = load_current_index_checked(&ix_sysvar)?;
        require!(current_index >= 1, AmmError::MissingBurnInstruction);
        let burn_ix = load_instruction_at_checked((current_index - 1) as usize, &ix_sysvar)?;

        // Must target the SPL Token program.
        require_keys_eq!(burn_ix.program_id, token::ID, AmmError::NotABurnInstruction);
        require!(!burn_ix.data.is_empty(), AmmError::MalformedBurn);

        // Decode the burned amount from a Burn / BurnChecked instruction.
        let burned_amount = match burn_ix.data[0] {
            SPL_TOKEN_BURN_TAG | SPL_TOKEN_BURN_CHECKED_TAG => {
                require!(burn_ix.data.len() >= 9, AmmError::MalformedBurn);
                u64::from_le_bytes(
                    burn_ix.data[1..9]
                        .try_into()
                        .map_err(|_| AmmError::MalformedBurn)?,
                )
            }
            _ => return err!(AmmError::NotABurnInstruction),
        };

        // SPL Burn accounts: [0]=source token account, [1]=mint, [2]=authority.
        require!(burn_ix.accounts.len() >= 3, AmmError::MalformedBurn);
        require_keys_eq!(
            burn_ix.accounts[1].pubkey,
            ctx.accounts.pool.redeemable_mint,
            AmmError::WrongMintBurned
        );
        require!(burn_ix.accounts[2].is_signer, AmmError::BurnNotSigned);
        require_keys_eq!(
            burn_ix.accounts[2].pubkey,
            ctx.accounts.user.key(),
            AmmError::WrongBurnAuthority
        );
        require!(burned_amount == amount, AmmError::BurnAmountMismatch);

        // ---- Payout: release the asset from the vault to the user ----
        let asset_mint = ctx.accounts.pool.asset_mint;
        let signer_seeds: &[&[&[u8]]] =
            &[&[b"pool", asset_mint.as_ref(), &[ctx.accounts.pool.bump]]];
        token::transfer(
            CpiContext::new_with_signer(
                ctx.accounts.token_program.to_account_info(),
                Transfer {
                    from: ctx.accounts.vault.to_account_info(),
                    to: ctx.accounts.user_asset.to_account_info(),
                    authority: ctx.accounts.pool.to_account_info(),
                },
                signer_seeds,
            ),
            amount,
        )?;
        Ok(())
    }
}

#[account]
#[derive(InitSpace)]
pub struct Pool {
    pub authority: Pubkey,
    pub asset_mint: Pubkey,
    pub redeemable_mint: Pubkey,
    pub vault: Pubkey,
    pub bump: u8,
}

#[derive(Accounts)]
pub struct InitializePool<'info> {
    #[account(mut)]
    pub authority: Signer<'info>,
    pub asset_mint: Account<'info, Mint>,
    #[account(
        init,
        payer = authority,
        space = 8 + Pool::INIT_SPACE,
        seeds = [b"pool", asset_mint.key().as_ref()],
        bump
    )]
    pub pool: Account<'info, Pool>,
    #[account(
        init,
        payer = authority,
        seeds = [b"redeemable", pool.key().as_ref()],
        bump,
        mint::decimals = asset_mint.decimals,
        mint::authority = pool,
    )]
    pub redeemable_mint: Account<'info, Mint>,
    #[account(
        init,
        payer = authority,
        associated_token::mint = asset_mint,
        associated_token::authority = pool,
    )]
    pub vault: Account<'info, TokenAccount>,
    pub token_program: Program<'info, Token>,
    pub associated_token_program: Program<'info, AssociatedToken>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct Deposit<'info> {
    #[account(mut)]
    pub user: Signer<'info>,
    #[account(
        seeds = [b"pool", pool.asset_mint.as_ref()],
        bump = pool.bump,
    )]
    pub pool: Account<'info, Pool>,
    #[account(mut, address = pool.redeemable_mint)]
    pub redeemable_mint: Account<'info, Mint>,
    #[account(mut, address = pool.vault)]
    pub vault: Account<'info, TokenAccount>,
    #[account(
        mut,
        constraint = user_asset.mint == pool.asset_mint @ AmmError::WrongAssetAccount,
        constraint = user_asset.owner == user.key() @ AmmError::WrongOwner,
    )]
    pub user_asset: Account<'info, TokenAccount>,
    #[account(
        mut,
        constraint = user_redeemable.mint == pool.redeemable_mint @ AmmError::WrongRedeemableAccount,
        constraint = user_redeemable.owner == user.key() @ AmmError::WrongOwner,
    )]
    pub user_redeemable: Account<'info, TokenAccount>,
    pub token_program: Program<'info, Token>,
}

#[derive(Accounts)]
pub struct Payout<'info> {
    #[account(mut)]
    pub user: Signer<'info>,
    #[account(
        seeds = [b"pool", pool.asset_mint.as_ref()],
        bump = pool.bump,
    )]
    pub pool: Account<'info, Pool>,
    #[account(mut, address = pool.vault)]
    pub vault: Account<'info, TokenAccount>,
    #[account(
        mut,
        constraint = user_asset.mint == pool.asset_mint @ AmmError::WrongAssetAccount,
        constraint = user_asset.owner == user.key() @ AmmError::WrongOwner,
    )]
    pub user_asset: Account<'info, TokenAccount>,
    pub token_program: Program<'info, Token>,
    /// CHECK: Instructions sysvar, validated by its well-known address. Read
    /// only via the `load_instruction_at_checked` helper.
    #[account(address = instructions_sysvar::ID)]
    pub instructions: UncheckedAccount<'info>,
}

#[error_code]
pub enum AmmError {
    #[msg("Settlement quantity must exceed zero for valid execution")]
    ZeroAmount,
    #[msg("No preceding burn detected in transaction pipeline for introspection")]
    MissingBurnInstruction,
    #[msg("Preceding instruction does not conform to SPL-Token burn specification")]
    NotABurnInstruction,
    #[msg("Burn instruction payload is structurally invalid or corrupted")]
    MalformedBurn,
    #[msg("Burn target mint does not match the pool redeemable mint address")]
    WrongMintBurned,
    #[msg("Burn instruction lacks required authority signature for validation")]
    BurnNotSigned,
    #[msg("Burn authority principal does not match the requesting settlement caller")]
    WrongBurnAuthority,
    #[msg("Burned quantity diverges from the requested settlement amount")]
    BurnAmountMismatch,
    #[msg("Supplied asset token account is not associated with the pool asset mint")]
    WrongAssetAccount,
    #[msg("Supplied redeemable token account is not associated with the pool redeemable mint")]
    WrongRedeemableAccount,
    #[msg("Token account ownership verification failed — principal mismatch")]
    WrongOwner,
}

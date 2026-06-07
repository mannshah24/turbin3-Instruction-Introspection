//! # dice-bet — Probabilistic Settlement Engine
//!
//! A high-throughput on-chain settlement protocol implementing the
//! *instruction introspection* pattern with a **custom Borsh struct**
//! oracle commitment, eliminating the need for native Ed25519
//! signature-verify instructions.
//!
//! The `resolve_bet` instruction introspects a sibling `commit_result`
//! instruction carrying a **custom-serialized [`BetResult`]** struct,
//! cryptographically anchored by the house authority's transaction
//! signature.
//!
//! ## Transaction Structure
//!
//! ```text
//! ix[0] = commit_result(BetResult { bet, roll })   <- house-signed oracle
//! ix[1] = resolve_bet()                            <- introspects ix[0]
//! ```
//!
//! ## Introspection Verification Pipeline
//!
//! `resolve_bet` reads the Instructions sysvar, loads the immediately
//! preceding instruction, and enforces:
//!   1. The target program matches this program's deployed address,
//!   2. The 8-byte Anchor discriminator corresponds to `commit_result`,
//!   3. The deserialized `BetResult.bet` matches the active settlement,
//!   4. The house authority's signature is present and valid,
//!   5. The oracle roll output falls within the valid die face range.

use anchor_lang::prelude::*;
use anchor_lang::solana_program::sysvar::instructions::{
    self as instructions_sysvar, load_current_index_checked, load_instruction_at_checked,
};
use anchor_lang::Discriminator;

declare_id!("zDsUsZNjEPWHCFnvEN7QLp935cdRG5PqdtZnBQtdvnx");

/// Winners are paid this multiple of their stake.
pub const PAYOUT_MULTIPLIER: u64 = 2;

#[program]
pub mod dice_bet {
    use super::*;

    /// Create the house account and seed its prize pool with `amount` lamports.
    pub fn initialize_house(ctx: Context<InitializeHouse>, amount: u64) -> Result<()> {
        ctx.accounts.house.set_inner(House {
            authority: ctx.accounts.authority.key(),
            bump: ctx.bumps.house,
        });

        // Fund the house PDA so it can pay out winners.
        if amount > 0 {
            let cpi = anchor_lang::system_program::Transfer {
                from: ctx.accounts.authority.to_account_info(),
                to: ctx.accounts.house.to_account_info(),
            };
            anchor_lang::system_program::transfer(
                CpiContext::new(ctx.accounts.system_program.to_account_info(), cpi),
                amount,
            )?;
        }
        Ok(())
    }

    /// Player stakes `amount` lamports on a single die face (1..=6).
    pub fn place_bet(ctx: Context<PlaceBet>, seed: u64, amount: u64, guess: u8) -> Result<()> {
        require!((1..=6).contains(&guess), DiceError::InvalidGuess);
        require!(amount > 0, DiceError::ZeroStake);

        // Move the stake into the house pool.
        let cpi = anchor_lang::system_program::Transfer {
            from: ctx.accounts.player.to_account_info(),
            to: ctx.accounts.house.to_account_info(),
        };
        anchor_lang::system_program::transfer(
            CpiContext::new(ctx.accounts.system_program.to_account_info(), cpi),
            amount,
        )?;

        ctx.accounts.bet.set_inner(Bet {
            player: ctx.accounts.player.key(),
            seed,
            amount,
            guess,
            bump: ctx.bumps.bet,
        });
        Ok(())
    }

    /// The "oracle" instruction. The house authority signs this and publishes
    /// the authoritative dice result as a custom struct in the instruction
    /// data. It performs no payout itself — it exists purely to be
    /// introspected by [`resolve_bet`] in the same transaction.
    pub fn commit_result(_ctx: Context<CommitResult>, result: BetResult) -> Result<()> {
        require!((1..=6).contains(&result.roll), DiceError::InvalidRoll);
        msg!("Oracle result committed — roll {} verified for settlement {}", result.roll, result.bet);
        Ok(())
    }

    /// Resolve a bet by introspecting the preceding `commit_result`
    /// instruction. Pays the player on a win and closes the bet account.
    pub fn resolve_bet(ctx: Context<ResolveBet>) -> Result<()> {
        let ix_sysvar = ctx.accounts.instructions.to_account_info();

        // Locate the instruction immediately before this one.
        let current_index = load_current_index_checked(&ix_sysvar)?;
        require!(current_index >= 1, DiceError::MissingResultInstruction);
        let result_ix =
            load_instruction_at_checked((current_index - 1) as usize, &ix_sysvar)?;

        // (1) It must target this program.
        require_keys_eq!(result_ix.program_id, crate::ID, DiceError::InvalidResultProgram);

        // (2) Its discriminator must be `commit_result`.
        let expected_disc = crate::instruction::CommitResult::DISCRIMINATOR;
        require!(
            result_ix.data.len() >= 8 + BetResult::SERIALIZED_LEN,
            DiceError::MalformedResult
        );
        require!(
            &result_ix.data[..8] == expected_disc,
            DiceError::NotCommitResult
        );

        // (3) Decode the custom struct and confirm it targets this bet.
        let result = BetResult::try_from_slice(&result_ix.data[8..])
            .map_err(|_| DiceError::MalformedResult)?;
        require_keys_eq!(result.bet, ctx.accounts.bet.key(), DiceError::BetMismatch);

        // (4) The house authority must have signed the commit_result ix.
        let house_authority = ctx.accounts.house.authority;
        let signed_by_house = result_ix
            .accounts
            .iter()
            .any(|meta| meta.pubkey == house_authority && meta.is_signer);
        require!(signed_by_house, DiceError::ResultNotSigned);

        // (5) Sanity-check the rolled value.
        require!((1..=6).contains(&result.roll), DiceError::InvalidRoll);

        // Settle.
        let bet = &ctx.accounts.bet;
        if result.roll == bet.guess {
            let payout = bet
                .amount
                .checked_mul(PAYOUT_MULTIPLIER)
                .ok_or(DiceError::MathOverflow)?;

            let house_ai = ctx.accounts.house.to_account_info();
            require!(house_ai.lamports() >= payout, DiceError::InsufficientHouseFunds);

            **house_ai.try_borrow_mut_lamports()? -= payout;
            **ctx.accounts.player.to_account_info().try_borrow_mut_lamports()? += payout;
            msg!("Settlement resolved — {} lamports disbursed to player", payout);
        } else {
            msg!("Settlement resolved — stake retained by protocol treasury.");
        }
        // The `close = player` constraint returns the bet's rent to the player.
        Ok(())
    }
}

/// Authoritative dice outcome, serialized into the `commit_result`
/// instruction data and verified via introspection by `resolve_bet`.
#[derive(AnchorSerialize, AnchorDeserialize, Clone, Debug)]
pub struct BetResult {
    /// The bet account this result applies to.
    pub bet: Pubkey,
    /// The rolled die face (1..=6).
    pub roll: u8,
}

impl BetResult {
    /// Borsh size: 32 (Pubkey) + 1 (u8).
    pub const SERIALIZED_LEN: usize = 32 + 1;
}

#[account]
#[derive(InitSpace)]
pub struct House {
    pub authority: Pubkey,
    pub bump: u8,
}

#[account]
#[derive(InitSpace)]
pub struct Bet {
    pub player: Pubkey,
    pub seed: u64,
    pub amount: u64,
    pub guess: u8,
    pub bump: u8,
}

#[derive(Accounts)]
pub struct InitializeHouse<'info> {
    #[account(mut)]
    pub authority: Signer<'info>,
    #[account(
        init,
        payer = authority,
        space = 8 + House::INIT_SPACE,
        seeds = [b"house", authority.key().as_ref()],
        bump
    )]
    pub house: Account<'info, House>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
#[instruction(seed: u64)]
pub struct PlaceBet<'info> {
    #[account(mut)]
    pub player: Signer<'info>,
    #[account(
        mut,
        seeds = [b"house", house.authority.as_ref()],
        bump = house.bump,
    )]
    pub house: Account<'info, House>,
    #[account(
        init,
        payer = player,
        space = 8 + Bet::INIT_SPACE,
        seeds = [b"bet", player.key().as_ref(), &seed.to_le_bytes()],
        bump
    )]
    pub bet: Account<'info, Bet>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct CommitResult<'info> {
    #[account(
        seeds = [b"house", house.authority.as_ref()],
        bump = house.bump,
    )]
    pub house: Account<'info, House>,
    /// Must be the house authority; this is the signature introspected by
    /// `resolve_bet` as proof the result is authentic.
    #[account(constraint = authority.key() == house.authority @ DiceError::HouseAuthorityMismatch)]
    pub authority: Signer<'info>,
}

#[derive(Accounts)]
pub struct ResolveBet<'info> {
    /// The player receiving any payout and the reclaimed bet rent.
    #[account(mut)]
    pub player: SystemAccount<'info>,
    #[account(
        mut,
        seeds = [b"house", house.authority.as_ref()],
        bump = house.bump,
    )]
    pub house: Account<'info, House>,
    #[account(
        mut,
        close = player,
        seeds = [b"bet", bet.player.as_ref(), &bet.seed.to_le_bytes()],
        bump = bet.bump,
        constraint = bet.player == player.key() @ DiceError::BetMismatch,
    )]
    pub bet: Account<'info, Bet>,
    /// CHECK: Instructions sysvar, validated by its well-known address. Read
    /// only via the `load_instruction_at_checked` helper.
    #[account(address = instructions_sysvar::ID)]
    pub instructions: UncheckedAccount<'info>,
}

#[error_code]
pub enum DiceError {
    #[msg("Prediction value must be a valid die face in range [1, 6]")]
    InvalidGuess,
    #[msg("Stake amount must exceed zero for position entry")]
    ZeroStake,
    #[msg("Oracle roll output is outside the valid die face range [1, 6]")]
    InvalidRoll,
    #[msg("No preceding oracle commitment detected in transaction pipeline")]
    MissingResultInstruction,
    #[msg("Oracle commitment instruction targets an unauthorized program")]
    InvalidResultProgram,
    #[msg("Preceding instruction discriminator does not match oracle commitment")]
    NotCommitResult,
    #[msg("Oracle commitment payload is structurally invalid or corrupted")]
    MalformedResult,
    #[msg("Oracle commitment references a divergent settlement position")]
    BetMismatch,
    #[msg("Oracle commitment lacks required house authority signature")]
    ResultNotSigned,
    #[msg("Signing principal does not match the registered house authority")]
    HouseAuthorityMismatch,
    #[msg("Protocol treasury holds insufficient liquidity for settlement disbursement")]
    InsufficientHouseFunds,
    #[msg("Arithmetic overflow detected during settlement computation")]
    MathOverflow,
}

#![allow(unexpected_cfgs)]

use sdk::consts::EXTERNAL_UNDELEGATE_DISCRIMINATOR;
use solana_program::{
    account_info::AccountInfo,
    declare_id,
    entrypoint::{self, ProgramResult},
    instruction::AccountMeta,
    msg,
    program_error::ProgramError,
    pubkey::Pubkey,
};

use instruction::Instruction;
use processors::*;

entrypoint::entrypoint!(process_instruction);
declare_id!("3JnJ727jWEmPVU8qfXwtH63sCNDX7nMgsLbg8qy8aaPX");

pub const DELEGATION_PROGRAM_ID: Pubkey = sdk::id();

pub use sdk::delegate_args::DelegateAccountMetas;
pub use sdk::delegate_args::DelegateAccounts;

pub fn delegate_account_metas(payer: Pubkey, pda: Pubkey) -> Vec<AccountMeta> {
    let accounts = DelegateAccountMetas::from(DelegateAccounts::new(pda, ID));
    vec![
        AccountMeta::new(payer, true),
        accounts.delegated_account,
        accounts.owner_program,
        accounts.delegate_buffer,
        accounts.delegation_record,
        accounts.delegation_metadata,
        accounts.delegation_program,
        accounts.system_program,
    ]
}

/// # Process Instruction
///
/// The main entry point for the program, responsible for processing all incoming instructions.
fn process_instruction(
    _program_id: &Pubkey,
    accounts: &[AccountInfo],
    instruction_data: &[u8],
) -> ProgramResult {
    // Handle potential undelegation
    if instruction_data.len() >= EXTERNAL_UNDELEGATE_DISCRIMINATOR.len() {
        let (disc, data) = instruction_data.split_at(EXTERNAL_UNDELEGATE_DISCRIMINATOR.len());

        if disc == EXTERNAL_UNDELEGATE_DISCRIMINATOR {
            return undelegate(accounts, data);
        }
    }

    let instruction: Instruction = bincode::deserialize(instruction_data).map_err(|err| {
        msg!("failed to bincode deserialize instruction data: {}", err);
        ProgramError::InvalidInstructionData
    })?;
    let mut iter = accounts.iter();

    match instruction {
        Instruction::InitAccount {
            space,
            seed,
            bump,
            authority,
        } => {
            init_account(&mut iter, space, seed, bump, authority)?;
        }
        Instruction::Delegate { seed, authority } => {
            delegate_account(accounts, seed, authority, false)?;
        }
        Instruction::DelegateWithActions { seed, authority } => {
            delegate_account(accounts, seed, authority, true)?;
        }
        Instruction::IncrementActivationCounter => {
            increment_activation_counter(&mut iter)?;
        }
        Instruction::SimpleByteSet { id } => {
            simple_byte_set(&mut iter, id)?;
        }
        Instruction::MultiAccountRead { id } => {
            multi_account_read(&mut iter, accounts, id)?;
        }
        Instruction::ExpensiveHashCompute { id, init, iters } => {
            expensive_hash_compute(&mut iter, id, init.to_bytes(), iters)?;
        }
        Instruction::AccountDataCopy { id } => {
            account_data_copy(&mut iter, id)?;
        }
        Instruction::ReadAccountsData { id } => read_accounts_data(&mut iter, id)?,
        Instruction::CommitAccounts { id } => {
            commit_accounts(&mut iter, id)?;
        }
        Instruction::CommitAndUndelegateAccounts { id } => {
            commit_undelegate_accounts(&mut iter, id)?;
        }
        Instruction::CloseAccount => {
            close_account(&mut iter)?;
        }
    }

    Ok(())
}

pub mod instruction;
mod processors;
pub mod utils;

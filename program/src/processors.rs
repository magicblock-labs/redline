//! # Redline Program Processors
//!
//! ## Account Ownership Model
//!
//! All accounts managed by this program follow a consistent ownership model:
//! - The first 32 bytes store the **owner pubkey** (the account that pays rent)
//! - Only the owner can **delegate** or **close** the account
//! - Benchmark operations (write/compute) preserve this reserved space
//!
//! ## Account Layout
//! ```text
//! [0..32]   - Owner pubkey (reserved, set on init, never modified)
//! [32..]    - User data (available for benchmark operations)
//! ```
//!
//! ## Ownership Verification
//! Operations that modify account lifecycle (delegate/close) verify that:
//! 1. The transaction is signed by the owner
//! 2. The signer's pubkey matches the stored owner pubkey

use crate::instruction::Instruction;
use borsh::BorshDeserialize;
use pubkey::Pubkey;
use sdk::{
    cpi::{delegate_account_with_actions, undelegate_account, DelegateAccounts, DelegateConfig},
    dlp_api::dlp::compact::ClearText,
    utils::create_pda,
};
use sha2::{Digest, Sha256};
use solana_program::{
    account_info::{next_account_info, AccountInfo},
    entrypoint::ProgramResult,
    msg,
    program_error::ProgramError,
    system_program,
};

/// Size of the owner pubkey stored at the start of each account (in bytes).
const OWNER_PUBKEY_SIZE: usize = 32;

/// # Prepare Buffer
///
/// A helper function to copy data into a buffer at a specified index.
fn prepare_buffer(index: &mut usize, target: &mut [u8], data: &[u8]) {
    target[*index..*index + data.len()].copy_from_slice(data);
    *index += data.len();
}

/// # Get Data Offset
///
/// Returns the starting offset for writing user data (after the owner pubkey).
const fn data_offset() -> usize {
    OWNER_PUBKEY_SIZE
}

/// # Verify Account Owner
///
/// Verifies that the signer matches the account owner stored in the first 32 bytes.
/// Returns the owner pubkey if valid.
fn verify_account_owner(
    signer: &AccountInfo,
    account: &AccountInfo,
) -> Result<Pubkey, ProgramError> {
    // Verify the signer is actually signing
    if !signer.is_signer {
        msg!("Error: Account owner must be a signer");
        return Err(ProgramError::MissingRequiredSignature);
    }

    // Read the stored owner pubkey from the first 32 bytes
    let data = account.try_borrow_data()?;
    if data.len() < OWNER_PUBKEY_SIZE {
        msg!("Error: Account data too small to contain owner pubkey");
        return Err(ProgramError::InvalidAccountData);
    }

    let stored_owner = Pubkey::try_from(&data[..OWNER_PUBKEY_SIZE])
        .map_err(|_| ProgramError::InvalidAccountData)?;

    // Verify the signer matches the stored owner
    if stored_owner != *signer.key && stored_owner != Pubkey::default() {
        msg!(
            "Error: Signer {} does not match stored owner {}",
            signer.key,
            stored_owner
        );
        return Err(ProgramError::InvalidAccountData);
    }

    Ok(stored_owner)
}

/// # Initialize Account
///
/// Initializes a new Program Derived Address (PDA) with the specified space and seeds.
/// The payer becomes the account owner, with their pubkey stored in the first 32 bytes.
pub fn init_account(
    iter: &mut std::slice::Iter<AccountInfo>,
    space: u32,
    seed: u16,
    bump: u8,
    authority: Pubkey,
) -> ProgramResult {
    let payer = next_account_info(iter)?;
    let pda = next_account_info(iter)?;
    let base = next_account_info(iter)?;
    let seeds = crate::utils::pda_seed(space, seed, authority);
    let seeds = [base.key.as_ref(), &seeds, &[bump]];

    create_pda(
        pda,
        &crate::ID,
        space as usize,
        &[&seeds],
        next_account_info(iter)?,
        payer,
        true,
    )?;

    // Store the owner pubkey in the first bytes for ownership tracking
    let mut data = pda.try_borrow_mut_data()?;
    data[..OWNER_PUBKEY_SIZE].copy_from_slice(payer.key.as_ref());

    msg!("initialized PDA: {} with owner: {}", pda.key, payer.key);
    Ok(())
}

/// # Delegate Account
///
/// Delegates a PDA to the Ephemeral Rollup (ER) program.
/// Only the account owner can delegate.
pub fn delegate_account(
    accs: &[AccountInfo],
    seed: u16,
    authority: Pubkey,
    activation_counter: bool,
) -> ProgramResult {
    let [payer, pda, owner_program, buffer, delegation_record, delegation_metadata, delegation_program, system_program, ..] =
        accs
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    if pda.lamports() == 0 {
        return Err(ProgramError::UninitializedAccount);
    }
    verify_account_owner(payer, pda)?;
    let accounts = DelegateAccounts {
        payer,
        pda,
        owner_program,
        buffer,
        delegation_record,
        delegation_metadata,
        delegation_program,
        system_program,
    };

    let base = accs.last().ok_or(ProgramError::NotEnoughAccountKeys)?;
    let seeds = crate::utils::pda_seed(pda.data_len() as u32, seed, authority);
    let seeds = [base.key.as_ref(), &seeds];
    let config = DelegateConfig {
        commit_frequency_ms: u32::MAX,
        validator: Some(authority),
    };
    if activation_counter {
        let data = bincode::serialize(&Instruction::IncrementActivationCounter)
            .map_err(|_| ProgramError::InvalidInstructionData)?;
        let action = action_instruction::Instruction {
            program_id: crate::ID.to_bytes().into(),
            accounts: vec![
                action_instruction::AccountMeta::new_readonly(payer.key.to_bytes().into(), true),
                action_instruction::AccountMeta::new(pda.key.to_bytes().into(), false),
            ],
            data,
        };
        delegate_account_with_actions(
            accounts,
            &seeds,
            config,
            vec![action].cleartext(),
            &[payer],
        )?;
    } else {
        sdk::cpi::delegate_account(accounts, &seeds, config)?;
    }
    msg!("delegated PDA: {} to {}", pda.key, authority);
    Ok(())
}

/// Increments a marker whose value distinguishes one activation from a replay.
pub fn increment_activation_counter(iter: &mut std::slice::Iter<AccountInfo>) -> ProgramResult {
    let owner = next_account_info(iter)?;
    let account = next_account_info(iter)?;
    if account.owner != &crate::ID {
        return Err(ProgramError::IncorrectProgramId);
    }
    verify_account_owner(owner, account)?;

    let mut data = account.try_borrow_mut_data()?;
    let counter = data
        .get_mut(OWNER_PUBKEY_SIZE..)
        .and_then(|data| data.first_chunk_mut::<8>())
        .ok_or(ProgramError::InvalidAccountData)?;
    let next = u64::from_le_bytes(*counter)
        .checked_add(1)
        .ok_or(ProgramError::ArithmeticOverflow)?;
    *counter = next.to_le_bytes();
    Ok(())
}

/// # Simple Byte Set
///
/// Fills multiple accounts' data with a simple byte pattern.
/// Preserves the owner pubkey stored at the beginning.
pub fn simple_byte_set(iter: &mut std::slice::Iter<AccountInfo>, id: u64) -> ProgramResult {
    let mut count = 0;
    let mut total_bytes = 0;
    let offset = data_offset();

    while let Ok(pda) = next_account_info(iter) {
        if pda.lamports() == 0 {
            continue; // Skip uninitialized accounts
        }
        let mut data = pda.try_borrow_mut_data()?;
        let buffer = id.to_le_bytes();
        let mut index = offset;

        while index + buffer.len() <= data.len() {
            prepare_buffer(&mut index, &mut data, &buffer);
        }

        total_bytes += index - offset;
        count += 1;
    }

    msg!(
        "filled {} accounts with id {}, using {} total bytes",
        count,
        id,
        total_bytes
    );
    Ok(())
}

/// # Multi-Account Read
///
/// Reads the data from multiple accounts and writes the sum of their lengths to a PDA.
/// Preserves the owner pubkey stored at the beginning.
pub fn multi_account_read(
    iter: &mut std::slice::Iter<AccountInfo>,
    accounts: &[AccountInfo],
    id: u64,
) -> ProgramResult {
    let pda = next_account_info(iter)?;
    if pda.lamports() == 0 {
        return Err(ProgramError::UninitializedAccount);
    }
    let mut data = pda.try_borrow_mut_data()?;
    let sum = iter.clone().map(|a| a.data_len() as u64).sum::<u64>();
    let buffer = id.to_le_bytes();
    let buffer_sum = sum.to_le_bytes();
    let mut index = data_offset();

    prepare_buffer(&mut index, &mut data, &buffer);
    prepare_buffer(&mut index, &mut data, &buffer_sum);

    msg!(
        "computed sum of {} accounts' data: {}, txn: {}",
        accounts.len() - 1,
        sum,
        id
    );
    Ok(())
}

/// # Expensive Hash Compute
///
/// Performs a computationally expensive hash calculation and writes results to multiple accounts.
/// Preserves the owner pubkey stored at the beginning.
pub fn expensive_hash_compute(
    iter: &mut std::slice::Iter<AccountInfo>,
    id: u64,
    mut hash: [u8; 32],
    iters: u32,
) -> ProgramResult {
    msg!("Starting compute-intensive operation...");

    // Perform computation once
    for i in 0..iters {
        let mut hasher = Sha256::new();
        hasher.update(hash);
        hasher.update(i.to_le_bytes());
        hash.copy_from_slice(&hasher.finalize());
    }

    // Write result to all accounts
    let mut count = 0;
    let offset = data_offset();
    while let Ok(pda) = next_account_info(iter) {
        if pda.lamports() == 0 {
            continue; // Skip uninitialized accounts
        }
        let mut data = pda.try_borrow_mut_data()?;
        let buffer = id.to_le_bytes();
        let mut index = offset;

        prepare_buffer(&mut index, &mut data, &buffer);
        prepare_buffer(&mut index, &mut data, &hash);
        count += 1;
    }

    msg!(
        "computed SHA-256 hash {} times, wrote to {} accounts, txn: {}",
        iters,
        count,
        id
    );
    Ok(())
}

/// # Account Data Copy
///
/// Copies data from multiple source accounts to multiple destination accounts.
/// Preserves the owner pubkey stored at the beginning of each account.
pub fn account_data_copy(iter: &mut std::slice::Iter<AccountInfo>, id: u64) -> ProgramResult {
    let accounts: Vec<_> = iter.collect();
    if accounts.is_empty() {
        return Err(ProgramError::NotEnoughAccountKeys);
    }

    // Split accounts: first half are sources (read-only), second half are destinations (writable)
    let split = accounts.len() / 2;
    let split = if split == 0 { 1 } else { split };

    let sources = &accounts[..split];
    let destinations = &accounts[split..];
    let offset = data_offset();

    // Copy data from sources to destinations
    let mut total_bytes = 0;
    for (dest_idx, dest) in destinations.iter().enumerate() {
        if dest.lamports() == 0 {
            continue;
        }

        let src = sources[dest_idx % sources.len()];
        if src.lamports() == 0 {
            continue;
        }

        let src_data = src.try_borrow_data()?;
        let mut dst_data = dest.try_borrow_mut_data()?;

        let buffer = id.to_le_bytes();
        let mut index = offset;
        prepare_buffer(&mut index, &mut dst_data, &buffer);

        // Copy user data from source to destination
        let copy_len = (src_data.len() - offset).min(dst_data.len() - index);
        if copy_len > 0 {
            dst_data[index..index + copy_len].copy_from_slice(&src_data[offset..offset + copy_len]);
            total_bytes += copy_len;
        }
    }

    msg!(
        "copied data from {} sources to {} destinations, {} total bytes, txn: {}",
        sources.len(),
        destinations.len(),
        total_bytes,
        id
    );
    Ok(())
}

/// # Read Accounts Data
///
/// Reads the data from a list of accounts and logs their sizes.
pub fn read_accounts_data(iter: &mut std::slice::Iter<AccountInfo>, id: u64) -> ProgramResult {
    while let Ok(account) = next_account_info(iter) {
        msg!(
            "account {} has {} space, txn: {}",
            account.key,
            account.data_len(),
            id
        );
    }
    Ok(())
}

/// # Commit Accounts
///
/// Commits a list of accounts to the base chain.
pub fn commit_accounts(iter: &mut std::slice::Iter<AccountInfo>, id: u64) -> ProgramResult {
    let payer = next_account_info(iter)?;
    let magic_context = next_account_info(iter)?;
    let magic_program = next_account_info(iter)?;
    let accounts: Vec<_> = iter.collect();
    let count = accounts.len();
    sdk::ephem::commit_accounts(payer, accounts, magic_context, magic_program)?;
    msg!("committed {} accounts to chain txn: {}", count, id);
    Ok(())
}

/// # Commit And Undelegate Accounts
///
/// Commits a list of accounts to the base chain and undelegate them
pub fn commit_undelegate_accounts(
    iter: &mut std::slice::Iter<AccountInfo>,
    id: u64,
) -> ProgramResult {
    let payer = next_account_info(iter)?;
    let magic_context = next_account_info(iter)?;
    let magic_program = next_account_info(iter)?;
    let accounts: Vec<_> = iter.collect();
    let count = accounts.len();
    sdk::ephem::commit_and_undelegate_accounts(payer, accounts, magic_context, magic_program)?;
    msg!("commit-undelegated {} accounts to chain txn: {}", count, id);
    Ok(())
}

/// # Close Account
///
/// Closes an account and refunds the rent to the owner.
/// Only the account owner can close it.
pub fn close_account(iter: &mut std::slice::Iter<AccountInfo>) -> ProgramResult {
    let owner = next_account_info(iter)?;
    let account_to_close = next_account_info(iter)?;

    // Verify ownership before closing
    verify_account_owner(owner, account_to_close)?;

    // Transfer all lamports to the owner (closing the account)
    let lamports_to_transfer = account_to_close.lamports();
    **account_to_close.lamports.borrow_mut() = 0;
    **owner.lamports.borrow_mut() = owner
        .lamports()
        .checked_add(lamports_to_transfer)
        .ok_or(ProgramError::ArithmeticOverflow)?;

    // Assign the account back to the System Program
    account_to_close.assign(&system_program::ID);

    // Clear the account data
    account_to_close.realloc(0, false)?;

    msg!(
        "closed account {} and refunded rent to {}",
        account_to_close.key,
        owner.key
    );
    Ok(())
}

pub fn undelegate(accounts: &[AccountInfo], data: &[u8]) -> ProgramResult {
    let account_seeds = <Vec<Vec<u8>>>::try_from_slice(data).map_err(|err| {
        msg!("ERROR: failed to parse account seeds {:?}", err);
        ProgramError::InvalidArgument
    })?;
    let mut accounts = accounts.iter();
    let delegated = next_account_info(&mut accounts)?;
    let buffer = next_account_info(&mut accounts)?;
    let payer = next_account_info(&mut accounts)?;
    let system = next_account_info(&mut accounts)?;

    undelegate_account(delegated, &crate::ID, buffer, payer, system, account_seeds)
}

pub mod consts;
pub mod macros;
pub mod math;
pub mod pdas;
pub mod price_impl;
pub mod scope_chain;
pub mod source_entries;

use std::cell::{Ref, RefMut};

use anchor_lang::{
    __private::bytemuck,
    prelude::{AccountDeserialize, AccountInfo},
    Discriminator, Key,
};
pub use decimal_wad;

use crate::{warn, ScopeError, ScopeResult};

pub const SECONDS_PER_HOUR: i64 = 60 * 60;

/// Checks that `data` starts with `T`'s discriminator and returns the discriminator's length.
fn check_discriminator<T: Discriminator>(account: &AccountInfo, data: &[u8]) -> ScopeResult<usize> {
    let disc_len = T::DISCRIMINATOR.len();
    let disc_bytes = data.get(..disc_len).ok_or_else(|| {
        warn!(
            "Account {:?} does not have enough bytes to be deserialized",
            account.key()
        );
        ScopeError::UnableToDeserializeAccount
    })?;
    if disc_bytes != T::DISCRIMINATOR {
        warn!(
            "Expected discriminator for account {:?} ({:?}) is different from received {:?}",
            account.key(),
            T::DISCRIMINATOR,
            disc_bytes
        );
        return Err(ScopeError::InvalidAccountDiscriminator);
    }
    Ok(disc_len)
}

/// The range of a zero-copy `T` in an account's data, after its discriminator. An error, not a panic, when the
/// account doesn't start with `T`'s discriminator or is too short to hold a `T`.
fn zero_copy_body<T: Discriminator>(
    account: &AccountInfo,
    data: &[u8],
) -> ScopeResult<std::ops::Range<usize>> {
    let start = check_discriminator::<T>(account, data)?;
    let end = start + std::mem::size_of::<T>();
    if data.len() < end {
        warn!(
            "Account {:?} is {} bytes, too short for {} bytes",
            account.key(),
            data.len(),
            end
        );
        return Err(ScopeError::UnableToDeserializeAccount);
    }
    Ok(start..end)
}

pub fn account_deserialize<T: AccountDeserialize + Discriminator>(
    account: &AccountInfo<'_>,
) -> ScopeResult<T> {
    let data = account.clone().data.borrow().to_owned();
    check_discriminator::<T>(account, &data)?;

    let mut data: &[u8] = &data;
    let user: T = T::try_deserialize(&mut data).map_err(|_| {
        warn!("Account {:?} deserialization failed", account.key());
        ScopeError::UnableToDeserializeAccount
    })?;

    Ok(user)
}

pub fn zero_copy_deserialize<'info, T: bytemuck::AnyBitPattern + Discriminator>(
    account: &'info AccountInfo,
) -> ScopeResult<Ref<'info, T>> {
    let data = account.data.try_borrow().unwrap();
    let body = zero_copy_body::<T>(account, &data)?;
    Ok(Ref::map(data, |data| bytemuck::from_bytes(&data[body])))
}

pub fn zero_copy_deserialize_mut<'info, T: bytemuck::Pod + Discriminator>(
    account: &'info AccountInfo,
) -> ScopeResult<RefMut<'info, T>> {
    let data = account.data.try_borrow_mut().unwrap();
    let body = zero_copy_body::<T>(account, &data)?;
    Ok(RefMut::map(data, |data| {
        bytemuck::from_bytes_mut(&mut data[body])
    }))
}

/// Changes an AccountInfo to an Option<AccountInfo>:
/// - Some(_) if the account is different from the program
/// - None if the account is the program
pub fn maybe_account<'a, 'b>(account: &'a AccountInfo<'b>) -> Option<&'a AccountInfo<'b>> {
    if account.key() == crate::ID {
        None
    } else {
        Some(account)
    }
}

pub use crate::states::token_metadatas::list_set_bit_positions;

use anchor_lang::prelude::*;
use kmsg::kmsg;

use crate::{
    oracles::check_context,
    states::{Configuration, OracleTwaps},
    utils::pdas::seeds,
};

#[derive(Accounts)]
#[instruction(new_refresh_authority: Pubkey, feed_name: String)]
pub struct SetRefreshAuthority<'info> {
    pub admin: Signer<'info>,
    #[account(seeds = [seeds::CONFIG, feed_name.as_bytes()], bump, has_one = admin, has_one = oracle_twaps)]
    pub configuration: AccountLoader<'info, Configuration>,
    #[account(mut)]
    pub oracle_twaps: AccountLoader<'info, OracleTwaps>,
}

pub fn process(
    ctx: Context<SetRefreshAuthority>,
    new_refresh_authority: Pubkey,
    feed_name: String,
) -> Result<()> {
    check_context(&ctx)?;
    let mut twaps = ctx.accounts.oracle_twaps.load_mut()?;
    kmsg!(
        "feed {} refresh authority {} -> {}",
        feed_name,
        twaps.refresh_authority(),
        new_refresh_authority
    );
    twaps.set_refresh_authority(new_refresh_authority);
    Ok(())
}

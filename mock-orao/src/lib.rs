//! ORAO VRF simulado — SÓ para o validador local de testes. Nunca publicar.
//! Instrução: data = seed (32 bytes) [+ 5 bytes de código forçado, só para testes]. Contas: [payer (signer, w), randomness PDA (w), system program].
//! Cria a conta ["orao-vrf-randomness-request", seed] com o layout RandomnessV2 já "Fulfilled".
use solana_program::{
    account_info::{next_account_info, AccountInfo}, entrypoint, entrypoint::ProgramResult, hash::{hash, hashv},
    program::invoke_signed, program_error::ProgramError, pubkey::Pubkey, rent::Rent, system_instruction, sysvar::Sysvar, clock::Clock,
};
entrypoint!(process);
fn process(program_id: &Pubkey, accounts: &[AccountInfo], data: &[u8]) -> ProgramResult {
    let it = &mut accounts.iter();
    let payer = next_account_info(it)?;
    let acc = next_account_info(it)?;
    let sys = next_account_info(it)?;
    if (data.len() != 32 && data.len() != 37) || !payer.is_signer { return Err(ProgramError::InvalidArgument); }
    let seed: [u8; 32] = data[..32].try_into().unwrap();
    let (addr, bump) = Pubkey::find_program_address(&[b"orao-vrf-randomness-request", &seed], program_id);
    if addr != *acc.key { return Err(ProgramError::InvalidSeeds); }
    let size = 8 + 1 + 32 + 32 + 64;
    invoke_signed(
        &system_instruction::create_account(payer.key, acc.key, Rent::get()?.minimum_balance(size), size as u64, program_id),
        &[payer.clone(), acc.clone(), sys.clone()],
        &[&[b"orao-vrf-randomness-request", &seed, &[bump]]],
    )?;
    let slot = Clock::get()?.slot.to_le_bytes();
    let a = hashv(&[b"mock-orao-1", &seed, &slot]).to_bytes();
    let b = hashv(&[b"mock-orao-2", &seed, &slot]).to_bytes();
    let mut d = acc.try_borrow_mut_data()?;
    d[..8].copy_from_slice(&hash(b"account:RandomnessV2").to_bytes()[..8]);
    d[8] = 1;
    d[9..41].copy_from_slice(payer.key.as_ref());
    d[41..73].copy_from_slice(&seed);
    d[73..105].copy_from_slice(&a);
    d[105..137].copy_from_slice(&b);
    // Teste: se vierem 5 caracteres extra, força esse código (u64 % 36 == índice do caractere)
    if data.len() == 37 {
        const AL: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        for i in 0..5 {
            let idx = AL.iter().position(|c| *c == data[32 + i]).ok_or(ProgramError::InvalidArgument)? as u64;
            let v = idx + 36 * (1_000_003 + i as u64 * 7919);
            d[73 + i * 8..81 + i * 8].copy_from_slice(&v.to_le_bytes());
        }
    }
    Ok(())
}

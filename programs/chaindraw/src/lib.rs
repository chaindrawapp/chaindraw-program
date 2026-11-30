//! ChainDraw — rifa semanal on-chain na Solana.
//!
//! • Bilhete = 1 USDC ou 1 USDT (6 casas decimais) com um código de 5 caracteres [A-Z0-9].
//! • Compras abertas até `close_ts` (sexta 18:00 UTC por defeito); sorteio a partir de `draw_ts` (20:00 UTC).
//! • O código vencedor vem do ORAO VRF (aleatoriedade verificável). A "seed" do pedido só é conhecida
//!   depois do fecho das vendas, por isso ninguém pode conhecer o resultado antes de fechar.
//! • 5/5 acertos → os vencedores dividem o prémio (60%).
//!   Sem 5/5 → quem tem exatamente 4/5 (mesma posição) divide metade do prémio; a outra metade vai para as reservas.
//!   Sem vencedores → o prémio passa para a semana seguinte (acumulado, sem limite).
//!   Restantes 40%: projetos 10%, legal 10%, equipa 10%, reservas 10% (configurável, fixado por ronda).
//! • NFTs Supporter (Metaplex Core): coleções criadas pelo programa; cada uma dá um desconto (bps) no bilhete
//!   a quem as tiver na carteira no momento da compra. O pagamento do NFT vai para a carteira da equipa.
//! • Community Shop: quem tem um NFT Supporter pode pô-lo à venda pelo preço que quiser; quem compra paga
//!   esse preço diretamente ao vendedor (sem comissão) e recebe o NFT e o desconto.
//! • O número máximo de NFTs de cada nível só pode baixar, nunca subir.
//! • Todas as etapas após o fecho são "permissionless": o servidor (bot) chama-as, mas qualquer pessoa pode,
//!   por isso o sistema não depende de confiança no operador.

#![allow(unused_variables)]
use anchor_lang::prelude::*;
use solana_sha256_hasher::{hash as sha256, hashv};
use anchor_lang::solana_program::{
    instruction::{AccountMeta, Instruction},
    program::invoke_signed,
    sysvar,
};
use anchor_spl::associated_token::AssociatedToken;
use anchor_spl::token_interface::{
    transfer_checked, Mint, TokenAccount, TokenInterface, TransferChecked,
};

// Program ID: devnet por defeito; com `--features mainnet` usa o ID de produção.
#[cfg(feature = "mainnet")]
declare_id!("5TUpP4hsu5Tnu6wrEh9iSbkkNLpdJHLDefYmqPWRr4ES");
#[cfg(not(feature = "mainnet"))]
declare_id!("GavfGg8mD94EwtCbB7gyN7qHEsHLjr7BFBNCFtGTMd5L");

// ----------------------------------------------------------------------------
// Constantes
// ----------------------------------------------------------------------------
pub const CODE_LEN: usize = 5;
pub const ALPHABET: &[u8; 36] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
pub const PAGE_CAPACITY: usize = 240;
/// A página seguinte pode ser criada quando faltam ≤ PAGE_PREFETCH lugares na atual (os jogadores nunca esperam).
pub const PAGE_PREFETCH: u64 = 120;
pub const BPS: u64 = 10_000;
pub const MAX_DISCOUNT_BPS: u16 = 5_000;

pub const SEED_CONFIG: &[u8] = b"config";
pub const SEED_AUTHORITY: &[u8] = b"authority";
pub const SEED_ROUND: &[u8] = b"round";
pub const SEED_PAGE: &[u8] = b"page";
pub const SEED_TIER: &[u8] = b"tier";
pub const SEED_JACKPOT: &[u8] = b"jackpot";
pub const SEED_LISTING: &[u8] = b"listing";

/// Programa ORAO VRF (mainnet e devnet usam o mesmo ID).
pub const ORAO_VRF_ID: Pubkey = pubkey!("VRFzZoJdhFWL8rkvu87LpKM3RbcVezpMEc6X5GVDr7y");
pub const ORAO_RANDOMNESS_SEED: &[u8] = b"orao-vrf-randomness-request";
/// Programa Metaplex Core.
pub const MPL_CORE_ID: Pubkey = pubkey!("CoREENxT6tW1HoK8ypY1SxRMZTcVPm7R94rH4PZNhX7d");

pub const STATUS_OPEN: u8 = 0;
pub const STATUS_CLOSED: u8 = 1;
pub const STATUS_DRAWN: u8 = 2;
pub const STATUS_FINALIZED: u8 = 3;

#[program]
pub mod chaindraw {
    use super::*;

    // ------------------------------------------------------------------ admin
    pub fn initialize(ctx: Context<Initialize>, args: ConfigArgs) -> Result<()> {
        args.validate()?;
        let c = &mut ctx.accounts.config;
        c.admin = ctx.accounts.admin.key();
        c.mints = [ctx.accounts.mint0.key(), ctx.accounts.mint1.key()];
        c.decimals = [ctx.accounts.mint0.decimals, ctx.accounts.mint1.decimals];
        require!(c.decimals[0] == c.decimals[1], ChainDrawError::DecimalsMismatch);
        c.current_round = 0;
        c.bump = ctx.bumps.config;
        c.authority_bump = ctx.bumps.authority;
        c.apply(&args);
        emit!(ConfigUpdated { admin: c.admin });
        Ok(())
    }

    pub fn update_config(ctx: Context<AdminOnly>, args: ConfigArgs) -> Result<()> {
        args.validate()?;
        ctx.accounts.config.apply(&args);
        emit!(ConfigUpdated { admin: ctx.accounts.config.admin });
        Ok(())
    }

    pub fn set_admin(ctx: Context<AdminOnly>, new_admin: Pubkey) -> Result<()> {
        ctx.accounts.config.admin = new_admin;
        emit!(ConfigUpdated { admin: new_admin });
        Ok(())
    }

    /// Cria um nível de NFT Supporter (ex.: Típico 1%, Entusiasta 2%, Rei 5%, ou especiais como "Pai Natal").
    /// Cria também a coleção Metaplex Core, cuja autoridade é o PDA do programa.
    pub fn create_tier(ctx: Context<CreateTier>, id: u16, args: TierArgs) -> Result<()> {
        args.validate()?;
        let t = &mut ctx.accounts.tier;
        t.id = id;
        t.collection = ctx.accounts.collection.key();
        t.minted = 0;
        t.bump = ctx.bumps.tier;
        t.apply(&args);

        let data = mpl_create_collection_v2_data(&args.name, &args.uri);
        let ix = Instruction {
            program_id: MPL_CORE_ID,
            accounts: vec![
                AccountMeta::new(ctx.accounts.collection.key(), true),
                AccountMeta::new_readonly(ctx.accounts.authority.key(), false),
                AccountMeta::new(ctx.accounts.admin.key(), true),
                AccountMeta::new_readonly(ctx.accounts.system_program.key(), false),
            ],
            data,
        };
        invoke_signed(
            &ix,
            &[
                ctx.accounts.collection.to_account_info(),
                ctx.accounts.authority.to_account_info(),
                ctx.accounts.admin.to_account_info(),
                ctx.accounts.system_program.to_account_info(),
                ctx.accounts.mpl_core.to_account_info(),
            ],
            &[],
        )?;
        emit!(TierUpdated { id, collection: t.collection, discount_bps: t.discount_bps, price: t.price });
        Ok(())
    }

    pub fn update_tier(ctx: Context<UpdateTier>, id: u16, args: TierArgs) -> Result<()> {
        args.validate()?;
        let t = &mut ctx.accounts.tier;
        require!(supply_change_ok(t.max_supply, args.max_supply, t.minted), ChainDrawError::SupplyCanOnlyDecrease);
        t.apply(&args);
        emit!(TierUpdated { id: t.id, collection: t.collection, discount_bps: t.discount_bps, price: t.price });
        Ok(())
    }

    // --------------------------------------------------------- NFT Supporter
    /// Compra um NFT Supporter: paga `tier.price` (USDC ou USDT) à carteira da equipa e recebe o NFT.
    pub fn mint_supporter(ctx: Context<MintSupporter>, id: u16, mint_idx: u8) -> Result<()> {
        let cfg = &ctx.accounts.config;
        require!(!cfg.paused, ChainDrawError::Paused);
        let m = mint_index(mint_idx)?;
        require_keys_eq!(ctx.accounts.mint.key(), cfg.mints[m], ChainDrawError::WrongMint);
        let t = &mut ctx.accounts.tier;
        require!(t.active, ChainDrawError::TierInactive);
        require!(t.max_supply == 0 || t.minted < t.max_supply, ChainDrawError::SoldOut);

        transfer_checked(
            CpiContext::new(
                ctx.accounts.token_program.to_account_info(),
                TransferChecked {
                    from: ctx.accounts.buyer_ata.to_account_info(),
                    mint: ctx.accounts.mint.to_account_info(),
                    to: ctx.accounts.team_ata.to_account_info(),
                    authority: ctx.accounts.buyer.to_account_info(),
                },
            ),
            t.price,
            ctx.accounts.mint.decimals,
        )?;

        t.minted += 1;
        let name = format!("{} #{}", t.name, t.minted);
        let data = mpl_create_v2_data(&name, &t.uri);
        let ix = Instruction {
            program_id: MPL_CORE_ID,
            accounts: vec![
                AccountMeta::new(ctx.accounts.asset.key(), true),
                AccountMeta::new(ctx.accounts.collection.key(), false),
                AccountMeta::new_readonly(ctx.accounts.authority.key(), true),
                AccountMeta::new(ctx.accounts.buyer.key(), true),
                AccountMeta::new_readonly(ctx.accounts.buyer.key(), false),
                AccountMeta::new_readonly(MPL_CORE_ID, false), // update_authority: ausente (herda da coleção)
                AccountMeta::new_readonly(ctx.accounts.system_program.key(), false),
                AccountMeta::new_readonly(MPL_CORE_ID, false), // log_wrapper: ausente
            ],
            data,
        };
        let seeds: &[&[u8]] = &[SEED_AUTHORITY, &[cfg.authority_bump]];
        invoke_signed(
            &ix,
            &[
                ctx.accounts.asset.to_account_info(),
                ctx.accounts.collection.to_account_info(),
                ctx.accounts.authority.to_account_info(),
                ctx.accounts.buyer.to_account_info(),
                ctx.accounts.system_program.to_account_info(),
                ctx.accounts.mpl_core.to_account_info(),
            ],
            &[seeds],
        )?;
        emit!(SupporterMinted { tier: t.id, owner: ctx.accounts.buyer.key(), asset: ctx.accounts.asset.key(), price: t.price, mint: cfg.mints[m] });
        Ok(())
    }

    // ----------------------------------------------------------------- rondas
    /// Abre a próxima ronda (permissionless). A ronda anterior tem de estar fechada.
    /// Cria a conta do prémio acumulado (permissionless, uma única vez).
    pub fn init_jackpot(ctx: Context<InitJackpot>) -> Result<()> {
        let j = &mut ctx.accounts.jackpot;
        j.carry = [0, 0];
        j.bump = ctx.bumps.jackpot;
        Ok(())
    }

    pub fn open_round(ctx: Context<OpenRound>) -> Result<()> {
        let cfg = &mut ctx.accounts.config;
        require!(!cfg.paused, ChainDrawError::Paused);
        let now = Clock::get()?.unix_timestamp;
        let mut min_draw = i64::MIN;
        if cfg.current_round > 0 {
            let prev = ctx.accounts.prev_round.as_ref().ok_or(ChainDrawError::MissingPrevRound)?;
            require!(prev.id == cfg.current_round, ChainDrawError::MissingPrevRound);
            require!(prev.status >= STATUS_CLOSED, ChainDrawError::PrevRoundOpen);
            min_draw = prev.draw_ts;
        }
        // próxima data de sorteio no calendário cujo fecho ainda está no futuro
        let mut k: i64 = if now + cfg.close_gap > cfg.first_draw_ts {
            (now + cfg.close_gap - cfg.first_draw_ts) / cfg.period + 1
        } else { 0 };
        let mut draw = cfg.first_draw_ts + k * cfg.period;
        while draw <= min_draw || draw - cfg.close_gap <= now { k += 1; draw = cfg.first_draw_ts + k * cfg.period; }

        let id = cfg.current_round + 1;
        let r = &mut ctx.accounts.round;
        r.id = id;
        r.status = STATUS_OPEN;
        r.open_ts = now;
        r.draw_ts = draw;
        r.close_ts = draw - cfg.close_gap;
        r.price = cfg.ticket_price;
        r.split = cfg.split;
        r.claim_window = cfg.claim_window;
        r.bump = ctx.bumps.round;
        cfg.current_round = id;
        emit!(RoundOpened { id, close_ts: r.close_ts, draw_ts: r.draw_ts, price: r.price });
        Ok(())
    }

    /// Cria a página seguinte de bilhetes (240 bilhetes por página). Quem paga recebe o rent de volta ao fechar.
    pub fn create_page(ctx: Context<CreatePage>, round_id: u64) -> Result<()> {
        let r = &mut ctx.accounts.round;
        require!(r.status == STATUS_OPEN, ChainDrawError::RoundNotOpen);
        // só uma página "de reserva": a seguinte pode ser criada quando a atual está quase cheia
        require!(r.tickets + PAGE_PREFETCH >= r.pages as u64 * PAGE_CAPACITY as u64, ChainDrawError::PageNotFull);
        let mut p = ctx.accounts.page.load_init()?;
        p.round_id = round_id;
        p.payer = ctx.accounts.payer.key();
        p.index = r.pages;
        p.count = 0;
        p.settled = 0;
        p.bump = ctx.bumps.page;
        r.pages += 1;
        Ok(())
    }

    /// Compra 1..N bilhetes. `codes` = códigos de 5 caracteres [A-Z0-9].
    /// Se `discount_asset` + `tier` forem passados, aplica o desconto do NFT Supporter (tem de ser do comprador).
    pub fn buy_tickets(ctx: Context<BuyTickets>, round_id: u64, mint_idx: u8, codes: Vec<[u8; CODE_LEN]>) -> Result<()> {
        let cfg = &ctx.accounts.config;
        require!(!cfg.paused, ChainDrawError::Paused);
        let m = mint_index(mint_idx)?;
        require_keys_eq!(ctx.accounts.mint.key(), cfg.mints[m], ChainDrawError::WrongMint);
        let n = codes.len();
        require!(n >= 1 && n <= cfg.max_tickets_per_tx as usize, ChainDrawError::InvalidTicketCount);
        for c in codes.iter() { require!(valid_code(c), ChainDrawError::InvalidCode); }

        let now = Clock::get()?.unix_timestamp;
        let r = &mut ctx.accounts.round;
        require!(r.status == STATUS_OPEN && now < r.close_ts, ChainDrawError::SalesClosed);

        // desconto Supporter
        let mut discount: u16 = 0;
        if let (Some(asset), Some(tier)) = (ctx.accounts.discount_asset.as_ref(), ctx.accounts.tier.as_ref()) {
            verify_supporter(asset, &ctx.accounts.buyer.key(), &tier.collection)?;
            discount = tier.discount_bps;
        } else {
            require!(ctx.accounts.discount_asset.is_none() && ctx.accounts.tier.is_none(), ChainDrawError::InvalidArgs);
        }
        let unit = r.price.checked_mul(BPS - discount as u64).unwrap() / BPS;
        let total = unit.checked_mul(n as u64).ok_or(ChainDrawError::Overflow)?;

        let mut p = ctx.accounts.page.load_mut()?;
        require!(p.round_id == r.id, ChainDrawError::WrongPage);
        require!(p.index as u64 == r.tickets / PAGE_CAPACITY as u64, ChainDrawError::WrongPage);
        require!(p.count as usize + n <= PAGE_CAPACITY, ChainDrawError::PageFull);

        transfer_checked(
            CpiContext::new(
                ctx.accounts.token_program.to_account_info(),
                TransferChecked {
                    from: ctx.accounts.buyer_ata.to_account_info(),
                    mint: ctx.accounts.mint.to_account_info(),
                    to: ctx.accounts.vault.to_account_info(),
                    authority: ctx.accounts.buyer.to_account_info(),
                },
            ),
            total,
            ctx.accounts.mint.decimals,
        )?;

        let start = p.count;
        let owner = ctx.accounts.buyer.key();
        for (i, c) in codes.iter().enumerate() {
            let e = &mut p.entries[start as usize + i];
            e.owner = owner;
            e.code = *c;
            e.flags = 0;
        }
        p.count += n as u32;
        r.tickets += n as u64;
        r.pot[m] = r.pot[m].checked_add(total).ok_or(ChainDrawError::Overflow)?;
        emit!(TicketsBought { round: r.id, buyer: owner, page: p.index, start_index: start, codes, mint: cfg.mints[m], amount: total, discount_bps: discount });
        Ok(())
    }

    /// Fecha as vendas (permissionless, depois de `close_ts`) e fixa a seed do pedido ORAO.
    /// A seed inclui o hash de um slot posterior ao fecho → imprevisível antes do fecho.
    pub fn close_round(ctx: Context<CloseRound>, round_id: u64) -> Result<()> {
        let now = Clock::get()?.unix_timestamp;
        let r = &mut ctx.accounts.round;
        require!(r.status == STATUS_OPEN, ChainDrawError::RoundNotOpen);
        require!(now >= r.close_ts, ChainDrawError::TooEarly);
        if r.tickets == 0 {
            r.status = STATUS_FINALIZED; // ronda vazia: nada a sortear
            r.finalized_mask = 0b11;
            r.finalized_ts = now;
            emit!(RoundFinalized { id: r.id, code: [0; CODE_LEN], winner_tier: 0, winners: 0, per_winner: [0, 0] });
            return Ok(());
        }
        r.seed = compute_seed(&ctx.accounts.slot_hashes, r.key(), r.id, 0)?;
        r.status = STATUS_CLOSED;
        emit!(RoundClosed { id: r.id, seed: r.seed, tickets: r.tickets });
        Ok(())
    }

    /// Admin: se o ORAO não respondeu (24h depois do sorteio), gera uma nova seed.
    /// Só é possível se a aleatoriedade da seed atual NÃO estiver preenchida (não dá para "escolher" resultado).
    pub fn reroll_seed(ctx: Context<RerollSeed>, round_id: u64) -> Result<()> {
        let now = Clock::get()?.unix_timestamp;
        let r = &mut ctx.accounts.round;
        require!(r.status == STATUS_CLOSED, ChainDrawError::RoundNotClosed);
        require!(now >= r.draw_ts + 86_400, ChainDrawError::TooEarly);
        let acc = &ctx.accounts.randomness;
        require_keys_eq!(acc.key(), orao_randomness_address(&r.seed), ChainDrawError::WrongRandomnessAccount);
        require!(read_orao_randomness(acc, &r.seed).is_err(), ChainDrawError::AlreadyFulfilled);
        r.reroll += 1;
        r.seed = compute_seed(&ctx.accounts.slot_hashes, r.key(), r.id, r.reroll)?;
        emit!(RoundClosed { id: r.id, seed: r.seed, tickets: r.tickets });
        Ok(())
    }

    /// Revela o código vencedor a partir do ORAO VRF (permissionless, depois de `draw_ts`).
    pub fn reveal(ctx: Context<Reveal>, round_id: u64) -> Result<()> {
        let now = Clock::get()?.unix_timestamp;
        let r = &mut ctx.accounts.round;
        require!(r.status == STATUS_CLOSED, ChainDrawError::RoundNotClosed);
        require!(now >= r.draw_ts, ChainDrawError::TooEarly);
        require_keys_eq!(ctx.accounts.randomness.key(), orao_randomness_address(&r.seed), ChainDrawError::WrongRandomnessAccount);
        let rnd = read_orao_randomness(&ctx.accounts.randomness, &r.seed)?;
        r.code = code_from_randomness(&rnd);
        r.randomness = rnd;
        r.status = STATUS_DRAWN;
        emit!(RoundDrawn { id: r.id, code: r.code });
        Ok(())
    }

    /// Conta os acertos de uma página (permissionless).
    pub fn settle_page(ctx: Context<SettlePage>, round_id: u64, index: u32) -> Result<()> {
        let r = &mut ctx.accounts.round;
        require!(r.status == STATUS_DRAWN, ChainDrawError::RoundNotDrawn);
        let mut p = ctx.accounts.page.load_mut()?;
        require!(p.round_id == r.id, ChainDrawError::WrongPage);
        require!(p.settled == 0, ChainDrawError::AlreadySettled);
        let (mut n5, mut n4) = (0u64, 0u64);
        for e in p.entries[..p.count as usize].iter() {
            match matches(&e.code, &r.code) { 5 => n5 += 1, 4 => n4 += 1, _ => {} }
        }
        p.settled = 1;
        r.n5 += n5;
        r.n4 += n4;
        r.settled_pages += 1;
        Ok(())
    }

    /// Distribui o pote de uma moeda (permissionless, depois de todas as páginas contadas).
    pub fn finalize(ctx: Context<Finalize>, round_id: u64, mint_idx: u8) -> Result<()> {
        let m = mint_index(mint_idx)?;
        let cfg = &ctx.accounts.config;
        require_keys_eq!(ctx.accounts.mint.key(), cfg.mints[m], ChainDrawError::WrongMint);
        let r = &mut ctx.accounts.round;
        require!(r.status == STATUS_DRAWN, ChainDrawError::RoundNotDrawn);
        require!(r.settled_pages == r.pages, ChainDrawError::NotAllSettled);
        require!(r.finalized_mask & (1 << m) == 0, ChainDrawError::AlreadyFinalized);

        // prémio acumulado das semanas sem vencedor (fica no cofre): só sai com 5/5
        let j = &mut ctx.accounts.jackpot;
        let d = distribution(r.pot[m], &r.split, r.n5, r.n4, j.carry[m]);
        if d.carry != j.carry[m] { emit!(JackpotChanged { round: r.id, mint: cfg.mints[m], carry: d.carry }); }
        j.carry[m] = d.carry;
        r.winner_tier = d.winner_tier;
        r.winners = d.winners;
        r.per_winner[m] = d.per_winner;
        let cfg = &ctx.accounts.config;

        let a = &ctx.accounts;
        let bump = cfg.authority_bump;
        for (to, amount) in [(&a.projects_ata, d.projects), (&a.legal_ata, d.legal), (&a.team_ata, d.team), (&a.reserves_ata, d.reserves)] {
            vault_pay(&a.token_program, &a.vault, &a.mint, &a.authority, to, amount, bump)?;
        }
        let r = &mut ctx.accounts.round;

        r.finalized_mask |= 1 << m;
        if r.finalized_mask == 0b11 {
            r.status = STATUS_FINALIZED;
            r.finalized_ts = Clock::get()?.unix_timestamp;
            emit!(RoundFinalized { id: r.id, code: r.code, winner_tier: r.winner_tier, winners: r.winners, per_winner: r.per_winner });
        }
        Ok(())
    }

    /// Paga o prémio de um bilhete vencedor ao dono (permissionless — o bot paga toda a gente automaticamente).
    pub fn claim(ctx: Context<Claim>, round_id: u64, page_index: u32, entry: u32, mint_idx: u8) -> Result<()> {
        let m = mint_index(mint_idx)?;
        let cfg = &ctx.accounts.config;
        require_keys_eq!(ctx.accounts.mint.key(), cfg.mints[m], ChainDrawError::WrongMint);
        let r = &mut ctx.accounts.round;
        require!(r.status == STATUS_FINALIZED, ChainDrawError::RoundNotFinalized);
        let now = Clock::get()?.unix_timestamp;
        require!(now <= r.finalized_ts + r.claim_window, ChainDrawError::ClaimExpired);
        require!(r.swept_mask & (1 << m) == 0, ChainDrawError::ClaimExpired);

        let mut p = ctx.accounts.page.load_mut()?;
        require!(p.round_id == r.id, ChainDrawError::WrongPage);
        require!((entry as usize) < p.count as usize, ChainDrawError::InvalidArgs);
        let e = &mut p.entries[entry as usize];
        require!(r.winner_tier > 0 && matches(&e.code, &r.code) == r.winner_tier as usize, ChainDrawError::NotAWinner);
        require!(e.flags & (1 << m) == 0, ChainDrawError::AlreadyClaimed);
        require_keys_eq!(ctx.accounts.owner_ata.owner, e.owner, ChainDrawError::WrongOwner);
        e.flags |= 1 << m;
        r.claimed[m] += 1;
        let amount = r.per_winner[m];
        let owner = e.owner;
        drop(p);
        if amount > 0 {
            let seeds: &[&[u8]] = &[SEED_AUTHORITY, &[cfg.authority_bump]];
            transfer_checked(
                CpiContext::new_with_signer(
                    ctx.accounts.token_program.to_account_info(),
                    TransferChecked {
                        from: ctx.accounts.vault.to_account_info(),
                        mint: ctx.accounts.mint.to_account_info(),
                        to: ctx.accounts.owner_ata.to_account_info(),
                        authority: ctx.accounts.authority.to_account_info(),
                    },
                    &[seeds],
                ),
                amount,
                ctx.accounts.mint.decimals,
            )?;
        }
        emit!(PrizeClaimed { round: r.id, owner, mint: cfg.mints[m], amount });
        Ok(())
    }

    /// Depois do prazo de reclamação, prémios não pagos vão para as reservas (permissionless).
    pub fn sweep_unclaimed(ctx: Context<Sweep>, round_id: u64, mint_idx: u8) -> Result<()> {
        let m = mint_index(mint_idx)?;
        let cfg = &ctx.accounts.config;
        require_keys_eq!(ctx.accounts.mint.key(), cfg.mints[m], ChainDrawError::WrongMint);
        let r = &mut ctx.accounts.round;
        require!(r.status == STATUS_FINALIZED, ChainDrawError::RoundNotFinalized);
        require!(Clock::get()?.unix_timestamp > r.finalized_ts + r.claim_window, ChainDrawError::TooEarly);
        require!(r.swept_mask & (1 << m) == 0, ChainDrawError::AlreadySwept);
        let left = r.per_winner[m] * (r.winners - r.claimed[m]);
        r.swept_mask |= 1 << m;
        if left > 0 {
            let seeds: &[&[u8]] = &[SEED_AUTHORITY, &[cfg.authority_bump]];
            transfer_checked(
                CpiContext::new_with_signer(
                    ctx.accounts.token_program.to_account_info(),
                    TransferChecked {
                        from: ctx.accounts.vault.to_account_info(),
                        mint: ctx.accounts.mint.to_account_info(),
                        to: ctx.accounts.reserves_ata.to_account_info(),
                        authority: ctx.accounts.authority.to_account_info(),
                    },
                    &[seeds],
                ),
                left,
                ctx.accounts.mint.decimals,
            )?;
        }
        Ok(())
    }

    /// Fecha uma página já paga e devolve o rent a quem a criou (permissionless).
    pub fn close_page(ctx: Context<ClosePage>, round_id: u64, index: u32) -> Result<()> {
        let r = &ctx.accounts.round;
        require!(r.status == STATUS_FINALIZED, ChainDrawError::RoundNotFinalized);
        let p = ctx.accounts.page.load()?;
        require!(p.round_id == r.id, ChainDrawError::WrongPage);
        require_keys_eq!(p.payer, ctx.accounts.payer.key(), ChainDrawError::WrongOwner);
        if r.winner_tier > 0 && r.swept_mask != 0b11 {
            for e in p.entries[..p.count as usize].iter() {
                if matches(&e.code, &r.code) == r.winner_tier as usize {
                    for m in 0..2 {
                        let owed = r.per_winner[m] > 0 && r.swept_mask & (1 << m) == 0;
                        require!(!owed || e.flags & (1 << m) != 0, ChainDrawError::UnclaimedPrizes);
                    }
                }
            }
        }
        Ok(())
    }
    // ------------------------------------------------------ Community Shop
    /// Põe um NFT Supporter à venda pelo preço escolhido. O NFT fica guardado pelo programa (escrow)
    /// até ser vendido ou retirado. Sem comissão: o vendedor recebe o preço inteiro.
    pub fn list_supporter(ctx: Context<ListSupporter>, id: u16, price: u64) -> Result<()> {
        require!(!ctx.accounts.config.paused, ChainDrawError::Paused);
        require!(price > 0, ChainDrawError::InvalidArgs);
        let seller = ctx.accounts.seller.key();
        verify_supporter(&ctx.accounts.asset.to_account_info(), &seller, &ctx.accounts.tier.collection)?;
        let l = &mut ctx.accounts.listing;
        l.seller = seller;
        l.asset = ctx.accounts.asset.key();
        l.collection = ctx.accounts.tier.collection;
        l.tier = id;
        l.price = price;
        l.created_ts = Clock::get()?.unix_timestamp;
        l.bump = ctx.bumps.listing;
        core_transfer(
            &ctx.accounts.asset, &ctx.accounts.collection, &ctx.accounts.seller.to_account_info(),
            &ctx.accounts.seller.to_account_info(), &ctx.accounts.listing.to_account_info(),
            &ctx.accounts.mpl_core, &ctx.accounts.system_program, None,
        )?;
        emit!(SupporterListed { tier: id, seller, asset: ctx.accounts.asset.key(), price });
        Ok(())
    }

    /// Retira o NFT da venda e devolve-o ao vendedor (e o rent da conta).
    pub fn cancel_listing(ctx: Context<CancelListing>) -> Result<()> {
        let l = &ctx.accounts.listing;
        let seeds: &[&[u8]] = &[SEED_LISTING, l.asset.as_ref(), &[l.bump]];
        core_transfer(
            &ctx.accounts.asset, &ctx.accounts.collection, &ctx.accounts.seller.to_account_info(),
            &l.to_account_info(), &ctx.accounts.seller.to_account_info(),
            &ctx.accounts.mpl_core, &ctx.accounts.system_program, Some(seeds),
        )?;
        emit!(ListingCancelled { asset: l.asset, seller: l.seller });
        Ok(())
    }

    /// Compra um NFT da Community Shop: paga o preço pedido (USDC ou USDT) diretamente ao vendedor
    /// e recebe o NFT. A equipa não recebe nada.
    pub fn buy_listing(ctx: Context<BuyListing>, mint_idx: u8, max_price: u64) -> Result<()> {
        let cfg = &ctx.accounts.config;
        require!(!cfg.paused, ChainDrawError::Paused);
        let m = mint_index(mint_idx)?;
        require_keys_eq!(ctx.accounts.mint.key(), cfg.mints[m], ChainDrawError::WrongMint);
        let l = &ctx.accounts.listing;
        require!(l.price <= max_price, ChainDrawError::PriceChanged);
        transfer_checked(
            CpiContext::new(
                ctx.accounts.token_program.to_account_info(),
                TransferChecked {
                    from: ctx.accounts.buyer_ata.to_account_info(),
                    mint: ctx.accounts.mint.to_account_info(),
                    to: ctx.accounts.seller_ata.to_account_info(),
                    authority: ctx.accounts.buyer.to_account_info(),
                },
            ),
            l.price,
            ctx.accounts.mint.decimals,
        )?;
        let seeds: &[&[u8]] = &[SEED_LISTING, l.asset.as_ref(), &[l.bump]];
        core_transfer(
            &ctx.accounts.asset, &ctx.accounts.collection, &ctx.accounts.buyer.to_account_info(),
            &l.to_account_info(), &ctx.accounts.buyer.to_account_info(),
            &ctx.accounts.mpl_core, &ctx.accounts.system_program, Some(seeds),
        )?;
        emit!(SupporterSold { tier: l.tier, seller: l.seller, buyer: ctx.accounts.buyer.key(), asset: l.asset, price: l.price, mint: cfg.mints[m] });
        Ok(())
    }
}

// ----------------------------------------------------------------------------
// Lógica pura (testada também off-chain)
// ----------------------------------------------------------------------------
pub fn valid_code(c: &[u8; CODE_LEN]) -> bool {
    c.iter().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

/// Número de posições iguais.
pub fn matches(a: &[u8; CODE_LEN], b: &[u8; CODE_LEN]) -> usize {
    a.iter().zip(b.iter()).filter(|(x, y)| x == y).count()
}

pub fn code_from_randomness(r: &[u8; 64]) -> [u8; CODE_LEN] {
    let mut out = [0u8; CODE_LEN];
    for (i, o) in out.iter_mut().enumerate() {
        let v = u64::from_le_bytes(r[i * 8..i * 8 + 8].try_into().unwrap());
        *o = ALPHABET[(v % 36) as usize];
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Distribution {
    pub projects: u64,
    pub legal: u64,
    pub team: u64,
    pub reserves: u64,
    pub per_winner: u64,
    pub winners: u64,
    pub winner_tier: u8,
    /// prémio acumulado depois desta ronda (fica no cofre para a ronda seguinte)
    pub carry: u64,
}

/// Divide o pote de uma ronda.
/// - 5/5: os vencedores dividem o prémio (60%) MAIS o acumulado das semanas anteriores; o acumulado volta a 0.
/// - só 4/5: dividem metade do prémio; a outra metade vai para as reservas; o acumulado mantém-se.
/// - sem vencedores: o prémio soma-se ao acumulado e passa para a semana seguinte.
/// Restos de arredondamento → reservas. Soma(saídas) + (carry_depois − carry_antes) == pote.
pub fn distribution(pot: u64, s: &Split, n5: u64, n4: u64, carry: u64) -> Distribution {
    let pct = |b: u16| (pot as u128 * b as u128 / BPS as u128) as u64;
    let prize = pct(s.prize_bps);
    let projects = pct(s.projects_bps);
    let legal = pct(s.legal_bps);
    let team = pct(s.team_bps);
    let mut reserves = pot - prize - projects - legal - team;
    if n5 > 0 {
        let total = prize + carry;
        let per = total / n5;
        reserves += total - per * n5;
        Distribution { projects, legal, team, reserves, per_winner: per, winners: n5, winner_tier: 5, carry: 0 }
    } else if n4 > 0 {
        let per = (prize / 2) / n4;
        reserves += prize - per * n4;
        Distribution { projects, legal, team, reserves, per_winner: per, winners: n4, winner_tier: 4, carry }
    } else {
        Distribution { projects, legal, team, reserves, per_winner: 0, winners: 0, winner_tier: 0, carry: carry + prize }
    }
}

fn vault_pay<'info>(
    token_program: &Interface<'info, TokenInterface>,
    vault: &InterfaceAccount<'info, TokenAccount>,
    mint: &InterfaceAccount<'info, Mint>,
    authority: &UncheckedAccount<'info>,
    to: &InterfaceAccount<'info, TokenAccount>,
    amount: u64,
    bump: u8,
) -> Result<()> {
    if amount == 0 { return Ok(()); }
    let seeds: &[&[u8]] = &[SEED_AUTHORITY, &[bump]];
    transfer_checked(
        CpiContext::new_with_signer(
            token_program.to_account_info(),
            TransferChecked { from: vault.to_account_info(), mint: mint.to_account_info(), to: to.to_account_info(), authority: authority.to_account_info() },
            &[seeds],
        ),
        amount,
        mint.decimals,
    )
}

fn mint_index(i: u8) -> Result<usize> {
    require!(i < 2, ChainDrawError::WrongMint);
    Ok(i as usize)
}

fn compute_seed(slot_hashes: &AccountInfo, round: Pubkey, id: u64, reroll: u8) -> Result<[u8; 32]> {
    require_keys_eq!(slot_hashes.key(), sysvar::slot_hashes::ID, ChainDrawError::InvalidArgs);
    let data = slot_hashes.try_borrow_data()?;
    require!(data.len() >= 48, ChainDrawError::InvalidArgs);
    // layout: u64 len | (u64 slot, [u8;32] hash)*  → hash do slot mais recente em [16..48]
    let recent = &data[16..48];
    let clock = Clock::get()?;
    Ok(hashv(&[b"chaindraw-draw", round.as_ref(), &id.to_le_bytes(), recent, &clock.slot.to_le_bytes(), &[reroll]]).to_bytes())
}

pub fn orao_randomness_address(seed: &[u8; 32]) -> Pubkey {
    Pubkey::find_program_address(&[ORAO_RANDOMNESS_SEED, seed], &ORAO_VRF_ID).0
}

/// Lê uma conta ORAO `RandomnessV2` já preenchida.
/// Layout: [8 discriminador][1 estado: 0=Pending 1=Fulfilled][32 client][32 seed][64 randomness]
pub fn read_orao_randomness(acc: &AccountInfo, seed: &[u8; 32]) -> Result<[u8; 64]> {
    require_keys_eq!(*acc.owner, ORAO_VRF_ID, ChainDrawError::RandomnessNotReady);
    let d = acc.try_borrow_data()?;
    require!(d.len() >= 8 + 1 + 32 + 32 + 64, ChainDrawError::RandomnessNotReady);
    let disc = &sha256(b"account:RandomnessV2").to_bytes()[..8];
    require!(&d[..8] == disc, ChainDrawError::RandomnessNotReady);
    require!(d[8] == 1, ChainDrawError::RandomnessNotReady);
    require!(&d[41..73] == seed, ChainDrawError::WrongRandomnessAccount);
    let mut out = [0u8; 64];
    out.copy_from_slice(&d[73..137]);
    require!(out.iter().any(|b| *b != 0), ChainDrawError::RandomnessNotReady);
    Ok(out)
}

/// Verifica que `asset` é um NFT Metaplex Core do `owner` e pertence à coleção `collection`.
/// Layout AssetV1: [1 key=1][32 owner][1 update_authority tag: 2=Collection][32 collection]...
pub fn verify_supporter(asset: &AccountInfo, owner: &Pubkey, collection: &Pubkey) -> Result<()> {
    require_keys_eq!(*asset.owner, MPL_CORE_ID, ChainDrawError::InvalidSupporter);
    let d = asset.try_borrow_data()?;
    require!(d.len() >= 66, ChainDrawError::InvalidSupporter);
    require!(d[0] == 1, ChainDrawError::InvalidSupporter);
    require!(&d[1..33] == owner.as_ref(), ChainDrawError::InvalidSupporter);
    require!(d[33] == 2 && &d[34..66] == collection.as_ref(), ChainDrawError::InvalidSupporter);
    Ok(())
}

/// O máximo de NFTs de um nível só pode baixar (nunca subir) e nunca abaixo dos já vendidos.
/// 0 = sem limite; passar de "sem limite" para um limite conta como baixar.
pub fn supply_change_ok(current: u32, new: u32, minted: u32) -> bool {
    if new == 0 { return current == 0; }
    new >= minted && (current == 0 || new <= current)
}

/// Metaplex Core TransferV1 (índice 14), compression_proof = None.
#[allow(clippy::too_many_arguments)]
fn core_transfer<'info>(
    asset: &UncheckedAccount<'info>,
    collection: &UncheckedAccount<'info>,
    payer: &AccountInfo<'info>,
    authority: &AccountInfo<'info>,
    new_owner: &AccountInfo<'info>,
    mpl_core: &UncheckedAccount<'info>,
    system_program: &Program<'info, System>,
    signer: Option<&[&[u8]]>,
) -> Result<()> {
    let ix = Instruction {
        program_id: MPL_CORE_ID,
        accounts: vec![
            AccountMeta::new(asset.key(), false),
            AccountMeta::new_readonly(collection.key(), false),
            AccountMeta::new(payer.key(), true),
            AccountMeta::new_readonly(authority.key(), true),
            AccountMeta::new_readonly(new_owner.key(), false),
            AccountMeta::new_readonly(system_program.key(), false),
            AccountMeta::new_readonly(MPL_CORE_ID, false), // log_wrapper: ausente
        ],
        data: vec![14u8, 0u8],
    };
    let infos = [
        asset.to_account_info(), collection.to_account_info(), payer.clone(), authority.clone(),
        new_owner.clone(), system_program.to_account_info(), mpl_core.to_account_info(),
    ];
    match signer {
        Some(s) => invoke_signed(&ix, &infos, &[s])?,
        None => invoke_signed(&ix, &infos, &[])?,
    }
    Ok(())
}

fn borsh_str(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u32).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
}
/// Metaplex Core CreateV2 (índice 20): data_state=AccountState, name, uri, plugins=None, external=None
pub fn mpl_create_v2_data(name: &str, uri: &str) -> Vec<u8> {
    let mut d = vec![20u8, 0u8];
    borsh_str(&mut d, name);
    borsh_str(&mut d, uri);
    d.extend_from_slice(&[0, 0]);
    d
}
/// Metaplex Core CreateCollectionV2 (índice 21): name, uri, plugins=None, external=None
pub fn mpl_create_collection_v2_data(name: &str, uri: &str) -> Vec<u8> {
    let mut d = vec![21u8];
    borsh_str(&mut d, name);
    borsh_str(&mut d, uri);
    d.extend_from_slice(&[0, 0]);
    d
}

// ----------------------------------------------------------------------------
// Estado
// ----------------------------------------------------------------------------
#[derive(AnchorSerialize, AnchorDeserialize, Clone, Copy, Debug, PartialEq, Eq, Default, InitSpace)]
pub struct Split {
    pub prize_bps: u16,
    pub projects_bps: u16,
    pub legal_bps: u16,
    pub team_bps: u16,
    pub reserves_bps: u16,
}

#[derive(AnchorSerialize, AnchorDeserialize, Clone, Debug)]
pub struct ConfigArgs {
    pub operator: Pubkey,
    pub reserves: Pubkey,
    pub projects: Pubkey,
    pub legal: Pubkey,
    pub team: Pubkey,
    pub split: Split,
    pub ticket_price: u64,
    pub max_tickets_per_tx: u8,
    pub first_draw_ts: i64,
    pub period: i64,
    pub close_gap: i64,
    pub claim_window: i64,
    pub paused: bool,
}
impl ConfigArgs {
    fn validate(&self) -> Result<()> {
        let s = &self.split;
        let sum = s.prize_bps as u64 + s.projects_bps as u64 + s.legal_bps as u64 + s.team_bps as u64 + s.reserves_bps as u64;
        require!(sum == BPS, ChainDrawError::InvalidSplit);
        require!(self.ticket_price > 0, ChainDrawError::InvalidArgs);
        require!(self.max_tickets_per_tx >= 1 && self.max_tickets_per_tx <= 20, ChainDrawError::InvalidArgs);
        require!(self.period >= 3600 && self.close_gap >= 60 && self.close_gap < self.period, ChainDrawError::InvalidArgs);
        require!(self.claim_window >= 86_400, ChainDrawError::InvalidArgs);
        Ok(())
    }
}

#[account]
#[derive(InitSpace)]
pub struct Config {
    pub admin: Pubkey,
    pub operator: Pubkey,
    pub mints: [Pubkey; 2],
    pub decimals: [u8; 2],
    pub reserves: Pubkey,
    pub projects: Pubkey,
    pub legal: Pubkey,
    pub team: Pubkey,
    pub split: Split,
    pub ticket_price: u64,
    pub max_tickets_per_tx: u8,
    pub first_draw_ts: i64,
    pub period: i64,
    pub close_gap: i64,
    pub claim_window: i64,
    pub paused: bool,
    pub current_round: u64,
    pub bump: u8,
    pub authority_bump: u8,
}
impl Config {
    fn apply(&mut self, a: &ConfigArgs) {
        self.operator = a.operator;
        self.reserves = a.reserves;
        self.projects = a.projects;
        self.legal = a.legal;
        self.team = a.team;
        self.split = a.split;
        self.ticket_price = a.ticket_price;
        self.max_tickets_per_tx = a.max_tickets_per_tx;
        self.first_draw_ts = a.first_draw_ts;
        self.period = a.period;
        self.close_gap = a.close_gap;
        self.claim_window = a.claim_window;
        self.paused = a.paused;
    }
}

#[derive(AnchorSerialize, AnchorDeserialize, Clone, Debug)]
pub struct TierArgs {
    pub name: String,
    pub uri: String,
    pub price: u64,
    pub discount_bps: u16,
    pub max_supply: u32,
    pub active: bool,
}
impl TierArgs {
    fn validate(&self) -> Result<()> {
        require!(!self.name.is_empty() && self.name.len() <= 24, ChainDrawError::InvalidArgs);
        require!(self.uri.len() <= 180, ChainDrawError::InvalidArgs);
        require!(self.discount_bps <= MAX_DISCOUNT_BPS, ChainDrawError::InvalidArgs);
        Ok(())
    }
}

#[account]
#[derive(InitSpace)]
pub struct Tier {
    pub id: u16,
    pub collection: Pubkey,
    #[max_len(24)]
    pub name: String,
    #[max_len(180)]
    pub uri: String,
    pub price: u64,
    pub discount_bps: u16,
    pub max_supply: u32,
    pub minted: u32,
    pub active: bool,
    pub bump: u8,
}
impl Tier {
    fn apply(&mut self, a: &TierArgs) {
        self.name = a.name.clone();
        self.uri = a.uri.clone();
        self.price = a.price;
        self.discount_bps = a.discount_bps;
        self.max_supply = a.max_supply;
        self.active = a.active;
    }
}

#[account]
#[derive(InitSpace)]
pub struct Round {
    pub id: u64,
    pub status: u8,
    pub open_ts: i64,
    pub close_ts: i64,
    pub draw_ts: i64,
    pub price: u64,
    pub split: Split,
    pub claim_window: i64,
    pub tickets: u64,
    pub pages: u32,
    pub settled_pages: u32,
    pub pot: [u64; 2],
    pub seed: [u8; 32],
    pub reroll: u8,
    pub randomness: [u8; 64],
    pub code: [u8; CODE_LEN],
    pub n5: u64,
    pub n4: u64,
    pub winner_tier: u8,
    pub winners: u64,
    pub per_winner: [u64; 2],
    pub claimed: [u64; 2],
    pub finalized_mask: u8,
    pub swept_mask: u8,
    pub finalized_ts: i64,
    pub bump: u8,
}

/// Prémio acumulado (por moeda) das rondas sem vencedor. O dinheiro está no cofre do programa.
#[account]
#[derive(InitSpace)]
pub struct Jackpot {
    pub carry: [u64; 2],
    pub bump: u8,
}

/// NFT Supporter à venda na Community Shop. O PDA ["listing", asset] é o dono do NFT enquanto está à venda.
#[account]
#[derive(InitSpace)]
pub struct Listing {
    pub seller: Pubkey,
    pub asset: Pubkey,
    pub collection: Pubkey,
    pub tier: u16,
    /// preço em unidades da moeda (6 casas), pago em USDC ou USDT à escolha de quem compra
    pub price: u64,
    pub created_ts: i64,
    pub bump: u8,
}

#[zero_copy]
#[derive(Default)]
pub struct Entry {
    pub owner: Pubkey,
    pub code: [u8; CODE_LEN],
    /// bit0 = prémio USDC pago, bit1 = prémio USDT pago
    pub flags: u8,
}

#[account(zero_copy)]
pub struct TicketPage {
    pub round_id: u64,
    pub payer: Pubkey,
    pub index: u32,
    pub count: u32,
    pub settled: u8,
    pub bump: u8,
    pub _pad: [u8; 6],
    pub entries: [Entry; PAGE_CAPACITY],
}

// ----------------------------------------------------------------------------
// Contas das instruções
// ----------------------------------------------------------------------------
#[derive(Accounts)]
pub struct Initialize<'info> {
    #[account(mut)]
    pub admin: Signer<'info>,
    #[account(init, payer = admin, space = 8 + Config::INIT_SPACE, seeds = [SEED_CONFIG], bump)]
    pub config: Account<'info, Config>,
    /// CHECK: PDA que detém os cofres e assina pelo programa
    #[account(seeds = [SEED_AUTHORITY], bump)]
    pub authority: UncheckedAccount<'info>,
    pub mint0: InterfaceAccount<'info, Mint>,
    pub mint1: InterfaceAccount<'info, Mint>,
    #[account(init, payer = admin, associated_token::mint = mint0, associated_token::authority = authority, associated_token::token_program = token_program0)]
    pub vault0: InterfaceAccount<'info, TokenAccount>,
    #[account(init, payer = admin, associated_token::mint = mint1, associated_token::authority = authority, associated_token::token_program = token_program1)]
    pub vault1: InterfaceAccount<'info, TokenAccount>,
    pub token_program0: Interface<'info, TokenInterface>,
    pub token_program1: Interface<'info, TokenInterface>,
    pub associated_token_program: Program<'info, AssociatedToken>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct AdminOnly<'info> {
    pub admin: Signer<'info>,
    #[account(mut, seeds = [SEED_CONFIG], bump = config.bump, has_one = admin @ ChainDrawError::Unauthorized)]
    pub config: Account<'info, Config>,
}

#[derive(Accounts)]
#[instruction(id: u16)]
pub struct CreateTier<'info> {
    #[account(mut)]
    pub admin: Signer<'info>,
    #[account(seeds = [SEED_CONFIG], bump = config.bump, has_one = admin @ ChainDrawError::Unauthorized)]
    pub config: Account<'info, Config>,
    #[account(init, payer = admin, space = 8 + Tier::INIT_SPACE, seeds = [SEED_TIER, &id.to_le_bytes()], bump)]
    pub tier: Account<'info, Tier>,
    /// CHECK: nova conta da coleção (keypair novo, assina); criada pelo Metaplex Core
    #[account(mut)]
    pub collection: Signer<'info>,
    /// CHECK: PDA autoridade (update authority da coleção)
    #[account(seeds = [SEED_AUTHORITY], bump = config.authority_bump)]
    pub authority: UncheckedAccount<'info>,
    /// CHECK: programa Metaplex Core
    #[account(address = MPL_CORE_ID)]
    pub mpl_core: UncheckedAccount<'info>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
#[instruction(id: u16)]
pub struct UpdateTier<'info> {
    pub admin: Signer<'info>,
    #[account(seeds = [SEED_CONFIG], bump = config.bump, has_one = admin @ ChainDrawError::Unauthorized)]
    pub config: Account<'info, Config>,
    #[account(mut, seeds = [SEED_TIER, &id.to_le_bytes()], bump = tier.bump)]
    pub tier: Account<'info, Tier>,
}

#[derive(Accounts)]
#[instruction(id: u16)]
pub struct MintSupporter<'info> {
    #[account(mut)]
    pub buyer: Signer<'info>,
    #[account(seeds = [SEED_CONFIG], bump = config.bump)]
    pub config: Account<'info, Config>,
    #[account(mut, seeds = [SEED_TIER, &id.to_le_bytes()], bump = tier.bump, has_one = collection)]
    pub tier: Account<'info, Tier>,
    /// CHECK: coleção Metaplex Core do nível (validada por has_one)
    #[account(mut)]
    pub collection: UncheckedAccount<'info>,
    /// CHECK: novo NFT (keypair novo, assina); criado pelo Metaplex Core
    #[account(mut)]
    pub asset: Signer<'info>,
    /// CHECK: PDA autoridade
    #[account(seeds = [SEED_AUTHORITY], bump = config.authority_bump)]
    pub authority: UncheckedAccount<'info>,
    pub mint: InterfaceAccount<'info, Mint>,
    #[account(mut, token::mint = mint, token::authority = buyer, token::token_program = token_program)]
    pub buyer_ata: InterfaceAccount<'info, TokenAccount>,
    #[account(mut, token::mint = mint, constraint = team_ata.owner == config.team @ ChainDrawError::WrongOwner, token::token_program = token_program)]
    pub team_ata: InterfaceAccount<'info, TokenAccount>,
    pub token_program: Interface<'info, TokenInterface>,
    /// CHECK: programa Metaplex Core
    #[account(address = MPL_CORE_ID)]
    pub mpl_core: UncheckedAccount<'info>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct InitJackpot<'info> {
    #[account(mut)]
    pub payer: Signer<'info>,
    #[account(init, payer = payer, space = 8 + Jackpot::INIT_SPACE, seeds = [SEED_JACKPOT], bump)]
    pub jackpot: Account<'info, Jackpot>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct OpenRound<'info> {
    #[account(mut)]
    pub payer: Signer<'info>,
    #[account(mut, seeds = [SEED_CONFIG], bump = config.bump)]
    pub config: Account<'info, Config>,
    #[account(seeds = [SEED_ROUND, &config.current_round.to_le_bytes()], bump = prev_round.bump)]
    pub prev_round: Option<Account<'info, Round>>,
    #[account(init, payer = payer, space = 8 + Round::INIT_SPACE, seeds = [SEED_ROUND, &(config.current_round + 1).to_le_bytes()], bump)]
    pub round: Account<'info, Round>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
#[instruction(round_id: u64)]
pub struct CreatePage<'info> {
    #[account(mut)]
    pub payer: Signer<'info>,
    #[account(mut, seeds = [SEED_ROUND, &round_id.to_le_bytes()], bump = round.bump)]
    pub round: Account<'info, Round>,
    #[account(init, payer = payer, space = 8 + std::mem::size_of::<TicketPage>(), seeds = [SEED_PAGE, &round_id.to_le_bytes(), &round.pages.to_le_bytes()], bump)]
    pub page: AccountLoader<'info, TicketPage>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
#[instruction(round_id: u64)]
pub struct BuyTickets<'info> {
    pub buyer: Signer<'info>,
    #[account(seeds = [SEED_CONFIG], bump = config.bump)]
    pub config: Account<'info, Config>,
    #[account(mut, seeds = [SEED_ROUND, &round_id.to_le_bytes()], bump = round.bump)]
    pub round: Account<'info, Round>,
    #[account(mut)]
    pub page: AccountLoader<'info, TicketPage>,
    pub mint: InterfaceAccount<'info, Mint>,
    #[account(mut, token::mint = mint, token::authority = buyer, token::token_program = token_program)]
    pub buyer_ata: InterfaceAccount<'info, TokenAccount>,
    /// CHECK: PDA autoridade
    #[account(seeds = [SEED_AUTHORITY], bump = config.authority_bump)]
    pub authority: UncheckedAccount<'info>,
    #[account(mut, associated_token::mint = mint, associated_token::authority = authority, associated_token::token_program = token_program)]
    pub vault: InterfaceAccount<'info, TokenAccount>,
    pub token_program: Interface<'info, TokenInterface>,
    /// CHECK: NFT Supporter (opcional) — validado em verify_supporter
    pub discount_asset: Option<UncheckedAccount<'info>>,
    /// Nível do NFT (conta do programa → autêntica)
    pub tier: Option<Account<'info, Tier>>,
}

#[derive(Accounts)]
#[instruction(round_id: u64)]
pub struct CloseRound<'info> {
    #[account(mut, seeds = [SEED_ROUND, &round_id.to_le_bytes()], bump = round.bump)]
    pub round: Account<'info, Round>,
    /// CHECK: sysvar SlotHashes (validado em compute_seed)
    pub slot_hashes: UncheckedAccount<'info>,
}

#[derive(Accounts)]
#[instruction(round_id: u64)]
pub struct RerollSeed<'info> {
    pub admin: Signer<'info>,
    #[account(seeds = [SEED_CONFIG], bump = config.bump, has_one = admin @ ChainDrawError::Unauthorized)]
    pub config: Account<'info, Config>,
    #[account(mut, seeds = [SEED_ROUND, &round_id.to_le_bytes()], bump = round.bump)]
    pub round: Account<'info, Round>,
    /// CHECK: conta ORAO da seed atual (validada pelo endereço)
    pub randomness: UncheckedAccount<'info>,
    /// CHECK: sysvar SlotHashes
    pub slot_hashes: UncheckedAccount<'info>,
}

#[derive(Accounts)]
#[instruction(round_id: u64)]
pub struct Reveal<'info> {
    #[account(mut, seeds = [SEED_ROUND, &round_id.to_le_bytes()], bump = round.bump)]
    pub round: Account<'info, Round>,
    /// CHECK: conta ORAO RandomnessV2 (validada em read_orao_randomness)
    pub randomness: UncheckedAccount<'info>,
}

#[derive(Accounts)]
#[instruction(round_id: u64, index: u32)]
pub struct SettlePage<'info> {
    #[account(mut, seeds = [SEED_ROUND, &round_id.to_le_bytes()], bump = round.bump)]
    pub round: Account<'info, Round>,
    #[account(mut, seeds = [SEED_PAGE, &round_id.to_le_bytes(), &index.to_le_bytes()], bump)]
    pub page: AccountLoader<'info, TicketPage>,
}

#[derive(Accounts)]
#[instruction(round_id: u64)]
pub struct Finalize<'info> {
    #[account(seeds = [SEED_CONFIG], bump = config.bump)]
    pub config: Box<Account<'info, Config>>,
    #[account(mut, seeds = [SEED_ROUND, &round_id.to_le_bytes()], bump = round.bump)]
    pub round: Box<Account<'info, Round>>,
    #[account(mut, seeds = [SEED_JACKPOT], bump = jackpot.bump)]
    pub jackpot: Box<Account<'info, Jackpot>>,
    pub mint: Box<InterfaceAccount<'info, Mint>>,
    /// CHECK: PDA autoridade
    #[account(seeds = [SEED_AUTHORITY], bump = config.authority_bump)]
    pub authority: UncheckedAccount<'info>,
    #[account(mut, associated_token::mint = mint, associated_token::authority = authority, associated_token::token_program = token_program)]
    pub vault: Box<InterfaceAccount<'info, TokenAccount>>,
    #[account(mut, token::mint = mint, constraint = reserves_ata.owner == config.reserves @ ChainDrawError::WrongOwner)]
    pub reserves_ata: Box<InterfaceAccount<'info, TokenAccount>>,
    #[account(mut, token::mint = mint, constraint = projects_ata.owner == config.projects @ ChainDrawError::WrongOwner)]
    pub projects_ata: Box<InterfaceAccount<'info, TokenAccount>>,
    #[account(mut, token::mint = mint, constraint = legal_ata.owner == config.legal @ ChainDrawError::WrongOwner)]
    pub legal_ata: Box<InterfaceAccount<'info, TokenAccount>>,
    #[account(mut, token::mint = mint, constraint = team_ata.owner == config.team @ ChainDrawError::WrongOwner)]
    pub team_ata: Box<InterfaceAccount<'info, TokenAccount>>,
    pub token_program: Interface<'info, TokenInterface>,
}

#[derive(Accounts)]
#[instruction(round_id: u64, page_index: u32)]
pub struct Claim<'info> {
    #[account(seeds = [SEED_CONFIG], bump = config.bump)]
    pub config: Box<Account<'info, Config>>,
    #[account(mut, seeds = [SEED_ROUND, &round_id.to_le_bytes()], bump = round.bump)]
    pub round: Box<Account<'info, Round>>,
    #[account(mut, seeds = [SEED_PAGE, &round_id.to_le_bytes(), &page_index.to_le_bytes()], bump)]
    pub page: AccountLoader<'info, TicketPage>,
    pub mint: Box<InterfaceAccount<'info, Mint>>,
    /// CHECK: PDA autoridade
    #[account(seeds = [SEED_AUTHORITY], bump = config.authority_bump)]
    pub authority: UncheckedAccount<'info>,
    #[account(mut, associated_token::mint = mint, associated_token::authority = authority, associated_token::token_program = token_program)]
    pub vault: Box<InterfaceAccount<'info, TokenAccount>>,
    #[account(mut, token::mint = mint)]
    pub owner_ata: Box<InterfaceAccount<'info, TokenAccount>>,
    pub token_program: Interface<'info, TokenInterface>,
}

#[derive(Accounts)]
#[instruction(round_id: u64)]
pub struct Sweep<'info> {
    #[account(seeds = [SEED_CONFIG], bump = config.bump)]
    pub config: Box<Account<'info, Config>>,
    #[account(mut, seeds = [SEED_ROUND, &round_id.to_le_bytes()], bump = round.bump)]
    pub round: Box<Account<'info, Round>>,
    pub mint: Box<InterfaceAccount<'info, Mint>>,
    /// CHECK: PDA autoridade
    #[account(seeds = [SEED_AUTHORITY], bump = config.authority_bump)]
    pub authority: UncheckedAccount<'info>,
    #[account(mut, associated_token::mint = mint, associated_token::authority = authority, associated_token::token_program = token_program)]
    pub vault: Box<InterfaceAccount<'info, TokenAccount>>,
    #[account(mut, token::mint = mint, constraint = reserves_ata.owner == config.reserves @ ChainDrawError::WrongOwner)]
    pub reserves_ata: Box<InterfaceAccount<'info, TokenAccount>>,
    pub token_program: Interface<'info, TokenInterface>,
}

#[derive(Accounts)]
#[instruction(round_id: u64, index: u32)]
pub struct ClosePage<'info> {
    /// CHECK: quem pagou a página (recebe o rent), validado contra page.payer
    #[account(mut)]
    pub payer: UncheckedAccount<'info>,
    #[account(seeds = [SEED_ROUND, &round_id.to_le_bytes()], bump = round.bump)]
    pub round: Account<'info, Round>,
    #[account(mut, close = payer, seeds = [SEED_PAGE, &round_id.to_le_bytes(), &index.to_le_bytes()], bump)]
    pub page: AccountLoader<'info, TicketPage>,
}

#[derive(Accounts)]
#[instruction(id: u16)]
pub struct ListSupporter<'info> {
    #[account(mut)]
    pub seller: Signer<'info>,
    #[account(seeds = [SEED_CONFIG], bump = config.bump)]
    pub config: Box<Account<'info, Config>>,
    #[account(seeds = [SEED_TIER, &id.to_le_bytes()], bump = tier.bump, has_one = collection)]
    pub tier: Box<Account<'info, Tier>>,
    /// CHECK: NFT Supporter (validado em verify_supporter)
    #[account(mut)]
    pub asset: UncheckedAccount<'info>,
    /// CHECK: coleção do nível (validada por has_one)
    #[account(mut)]
    pub collection: UncheckedAccount<'info>,
    #[account(init, payer = seller, space = 8 + Listing::INIT_SPACE, seeds = [SEED_LISTING, asset.key().as_ref()], bump)]
    pub listing: Box<Account<'info, Listing>>,
    /// CHECK: programa Metaplex Core
    #[account(address = MPL_CORE_ID)]
    pub mpl_core: UncheckedAccount<'info>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct CancelListing<'info> {
    #[account(mut)]
    pub seller: Signer<'info>,
    #[account(mut, close = seller, seeds = [SEED_LISTING, listing.asset.as_ref()], bump = listing.bump, has_one = seller @ ChainDrawError::WrongOwner, has_one = asset, has_one = collection)]
    pub listing: Box<Account<'info, Listing>>,
    /// CHECK: NFT (validado por has_one)
    #[account(mut)]
    pub asset: UncheckedAccount<'info>,
    /// CHECK: coleção (validada por has_one)
    #[account(mut)]
    pub collection: UncheckedAccount<'info>,
    /// CHECK: programa Metaplex Core
    #[account(address = MPL_CORE_ID)]
    pub mpl_core: UncheckedAccount<'info>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct BuyListing<'info> {
    #[account(mut)]
    pub buyer: Signer<'info>,
    #[account(seeds = [SEED_CONFIG], bump = config.bump)]
    pub config: Box<Account<'info, Config>>,
    #[account(mut, close = seller, seeds = [SEED_LISTING, listing.asset.as_ref()], bump = listing.bump, has_one = seller @ ChainDrawError::WrongOwner, has_one = asset, has_one = collection)]
    pub listing: Box<Account<'info, Listing>>,
    /// CHECK: vendedor (recebe o rent da conta da venda); validado por has_one
    #[account(mut)]
    pub seller: UncheckedAccount<'info>,
    /// CHECK: NFT (validado por has_one)
    #[account(mut)]
    pub asset: UncheckedAccount<'info>,
    /// CHECK: coleção (validada por has_one)
    #[account(mut)]
    pub collection: UncheckedAccount<'info>,
    pub mint: Box<InterfaceAccount<'info, Mint>>,
    #[account(mut, token::mint = mint, token::authority = buyer, token::token_program = token_program)]
    pub buyer_ata: Box<InterfaceAccount<'info, TokenAccount>>,
    #[account(mut, token::mint = mint, constraint = seller_ata.owner == listing.seller @ ChainDrawError::WrongOwner, token::token_program = token_program)]
    pub seller_ata: Box<InterfaceAccount<'info, TokenAccount>>,
    pub token_program: Interface<'info, TokenInterface>,
    /// CHECK: programa Metaplex Core
    #[account(address = MPL_CORE_ID)]
    pub mpl_core: UncheckedAccount<'info>,
    pub system_program: Program<'info, System>,
}

// ----------------------------------------------------------------------------
// Eventos (o site e o bot leem estes eventos para o histórico)
// ----------------------------------------------------------------------------
#[event] pub struct ConfigUpdated { pub admin: Pubkey }
#[event] pub struct TierUpdated { pub id: u16, pub collection: Pubkey, pub discount_bps: u16, pub price: u64 }
#[event] pub struct SupporterMinted { pub tier: u16, pub owner: Pubkey, pub asset: Pubkey, pub price: u64, pub mint: Pubkey }
#[event] pub struct RoundOpened { pub id: u64, pub close_ts: i64, pub draw_ts: i64, pub price: u64 }
#[event] pub struct TicketsBought { pub round: u64, pub buyer: Pubkey, pub page: u32, pub start_index: u32, pub codes: Vec<[u8; CODE_LEN]>, pub mint: Pubkey, pub amount: u64, pub discount_bps: u16 }
#[event] pub struct RoundClosed { pub id: u64, pub seed: [u8; 32], pub tickets: u64 }
#[event] pub struct RoundDrawn { pub id: u64, pub code: [u8; CODE_LEN] }
#[event] pub struct RoundFinalized { pub id: u64, pub code: [u8; CODE_LEN], pub winner_tier: u8, pub winners: u64, pub per_winner: [u64; 2] }
#[event] pub struct JackpotChanged { pub round: u64, pub mint: Pubkey, pub carry: u64 }
#[event] pub struct SupporterListed { pub tier: u16, pub seller: Pubkey, pub asset: Pubkey, pub price: u64 }
#[event] pub struct ListingCancelled { pub asset: Pubkey, pub seller: Pubkey }
#[event] pub struct SupporterSold { pub tier: u16, pub seller: Pubkey, pub buyer: Pubkey, pub asset: Pubkey, pub price: u64, pub mint: Pubkey }
#[event] pub struct PrizeClaimed { pub round: u64, pub owner: Pubkey, pub mint: Pubkey, pub amount: u64 }

#[error_code]
pub enum ChainDrawError {
    #[msg("Sem permissão")] Unauthorized,
    #[msg("Percentagens têm de somar 100%")] InvalidSplit,
    #[msg("Argumentos inválidos")] InvalidArgs,
    #[msg("As duas moedas têm de ter as mesmas casas decimais")] DecimalsMismatch,
    #[msg("Moeda errada")] WrongMint,
    #[msg("Sistema em pausa")] Paused,
    #[msg("Falta a ronda anterior")] MissingPrevRound,
    #[msg("A ronda anterior ainda está aberta")] PrevRoundOpen,
    #[msg("Ronda não está aberta")] RoundNotOpen,
    #[msg("Ronda não está fechada")] RoundNotClosed,
    #[msg("Sorteio ainda não feito")] RoundNotDrawn,
    #[msg("Ronda ainda não finalizada")] RoundNotFinalized,
    #[msg("Vendas fechadas")] SalesClosed,
    #[msg("Ainda é cedo")] TooEarly,
    #[msg("Número de bilhetes inválido")] InvalidTicketCount,
    #[msg("Código inválido (5 caracteres A-Z/0-9)")] InvalidCode,
    #[msg("Página errada")] WrongPage,
    #[msg("Página cheia")] PageFull,
    #[msg("A página atual ainda tem muitos lugares livres")] PageNotFull,
    #[msg("Página já contada")] AlreadySettled,
    #[msg("Nem todas as páginas foram contadas")] NotAllSettled,
    #[msg("Já distribuído")] AlreadyFinalized,
    #[msg("Este bilhete não é vencedor")] NotAWinner,
    #[msg("Prémio já pago")] AlreadyClaimed,
    #[msg("Prazo para receber o prémio expirou")] ClaimExpired,
    #[msg("Já transferido para reservas")] AlreadySwept,
    #[msg("Ainda há prémios por pagar nesta página")] UnclaimedPrizes,
    #[msg("Dono errado")] WrongOwner,
    #[msg("NFT Supporter inválido")] InvalidSupporter,
    #[msg("Nível NFT inativo")] TierInactive,
    #[msg("Esgotado")] SoldOut,
    #[msg("Conta de aleatoriedade errada")] WrongRandomnessAccount,
    #[msg("Aleatoriedade ainda não disponível")] RandomnessNotReady,
    #[msg("Aleatoriedade já disponível — não é possível trocar")] AlreadyFulfilled,
    #[msg("Overflow")] Overflow,
    #[msg("O máximo de NFTs só pode baixar")] SupplyCanOnlyDecrease,
    #[msg("O preço mudou")] PriceChanged,
}

// ----------------------------------------------------------------------------
// Testes unitários da lógica pura
// ----------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::*;
    const S: Split = Split { prize_bps: 6000, projects_bps: 1000, legal_bps: 1000, team_bps: 1000, reserves_bps: 1000 };
    fn sum(d: &Distribution) -> u64 { d.projects + d.legal + d.team + d.reserves + d.per_winner * d.winners }

    #[test] fn no_winner_prize_rolls_over() {
        let d = distribution(1_000_000_000, &S, 0, 0, 0);
        assert_eq!(d.winner_tier, 0);
        assert_eq!(d.reserves, 100_000_000); // só os 10% das reservas
        assert_eq!(d.carry, 600_000_000);    // os 60% passam para a semana seguinte
        assert_eq!(sum(&d) + d.carry, 1_000_000_000);
        let d2 = distribution(500_000_000, &S, 0, 0, d.carry); // segunda semana sem vencedor: acumula
        assert_eq!(d2.carry, 900_000_000);
    }
    #[test] fn five_winners_split_with_jackpot() {
        let d = distribution(1_000_000_000, &S, 3, 7, 0);
        assert_eq!(d.winner_tier, 5);
        assert_eq!(d.per_winner, 200_000_000);
        assert_eq!(d.carry, 0);
        assert_eq!(sum(&d), 1_000_000_000);
        let d = distribution(1_000_000_000, &S, 2, 0, 900_000_000); // 600 + 900 acumulado = 1500 / 2
        assert_eq!(d.per_winner, 750_000_000);
        assert_eq!(d.carry, 0);
        assert_eq!(sum(&d), 1_000_000_000 + 900_000_000);
    }
    #[test] fn four_of_five_half_prize_keeps_jackpot() {
        let d = distribution(1_000_000_000, &S, 0, 2, 123);
        assert_eq!(d.winner_tier, 4);
        assert_eq!(d.per_winner, 150_000_000);
        assert_eq!(d.reserves, 400_000_000); // 10% + 30%
        assert_eq!(d.carry, 123);            // o acumulado só sai com 5/5
        assert_eq!(sum(&d), 1_000_000_000);
    }
    #[test] fn rounding_goes_to_reserves() {
        for pot in [1u64, 7, 999_999, 1_234_567, 990_000 * 3 + 7] {
            for carry in [0u64, 1, 777_777] {
                for (a, b) in [(0, 0), (1, 0), (3, 0), (0, 3), (0, 7), (11, 13)] {
                    let d = distribution(pot, &S, a, b, carry);
                    assert_eq!(sum(&d) + d.carry, pot + carry, "pot {pot} carry {carry} n5 {a} n4 {b}");
                }
            }
        }
    }
    #[test] fn supply_only_decreases() {
        assert!(supply_change_ok(0, 2000, 10));   // sem limite → limite
        assert!(supply_change_ok(2000, 1500, 10));
        assert!(supply_change_ok(2000, 2000, 10));
        assert!(!supply_change_ok(2000, 2001, 10));
        assert!(!supply_change_ok(2000, 0, 10));  // voltar a "sem limite" = subir
        assert!(!supply_change_ok(2000, 9, 10));  // abaixo dos vendidos
        assert!(supply_change_ok(0, 0, 10));
    }
    #[test] fn matching() {
        assert_eq!(matches(b"ABC12", b"ABC12"), 5);
        assert_eq!(matches(b"ABC19", b"ABC12"), 4);
        assert_eq!(matches(b"BCA12", b"ABC12"), 2);
        assert!(valid_code(b"AZ09X"));
        assert!(!valid_code(b"ab123"));
        assert!(!valid_code(b"AB-12"));
    }
    #[test] fn code_alphabet() {
        let mut r = [0u8; 64];
        for (i, b) in r.iter_mut().enumerate() { *b = (i * 37 + 11) as u8; }
        let c = code_from_randomness(&r);
        assert!(valid_code(&c));
    }
    #[test] fn page_size_fits_cpi_limit() {
        assert!(8 + std::mem::size_of::<TicketPage>() <= 10_240);
    }
}

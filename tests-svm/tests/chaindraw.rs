//! Testes de integração: programa ChainDraw + Metaplex Core verdadeiros numa Solana simulada (LiteSVM).
use anchor_lang::{AccountDeserialize, InstructionData, ToAccountMetas};
use chaindraw::{accounts as acc, instruction as ix, ConfigArgs, Jackpot, Round, Split, TierArgs, ALPHABET, MPL_CORE_ID, ORAO_VRF_ID};
use litesvm::LiteSVM;
use solana_sdk::{
    account::Account,
    clock::Clock,
    hash::Hash,
    instruction::{AccountMeta, Instruction},
    program_pack::Pack,
    pubkey::Pubkey,
    signature::{Keypair, Signer},
    slot_hashes::SlotHashes,
    system_instruction, system_program, sysvar,
    transaction::Transaction,
};
use spl_associated_token_account::get_associated_token_address as ata;

const PRICE: u64 = 1_000_000; // 1 USDC/USDT
const T0: i64 = 1_800_000_000;
const DAY: i64 = 86_400;

struct Env {
    svm: LiteSVM,
    admin: Keypair,
    mints: [Pubkey; 2],
    wallets: [Keypair; 4], // reservas, projetos, legal, equipa
    pid: Pubkey,
    slot: u64,
}

fn pda(seeds: &[&[u8]]) -> Pubkey { Pubkey::find_program_address(seeds, &chaindraw::ID).0 }
fn config_pda() -> Pubkey { pda(&[b"config"]) }
fn authority_pda() -> Pubkey { pda(&[b"authority"]) }
fn round_pda(id: u64) -> Pubkey { pda(&[b"round", &id.to_le_bytes()]) }
fn page_pda(id: u64, i: u32) -> Pubkey { pda(&[b"page", &id.to_le_bytes(), &i.to_le_bytes()]) }
fn tier_pda(id: u16) -> Pubkey { pda(&[b"tier", &id.to_le_bytes()]) }
fn jackpot_pda() -> Pubkey { pda(&[b"jackpot"]) }
fn code(s: &str) -> [u8; 5] { s.as_bytes().try_into().unwrap() }

impl Env {
    fn new() -> Self {
        let mut svm = LiteSVM::new();
        let root = env!("CARGO_MANIFEST_DIR");
        svm.add_program_from_file(chaindraw::ID, format!("{root}/../target/deploy/chaindraw.so")).unwrap();
        svm.add_program_from_file(MPL_CORE_ID, format!("{root}/../fixtures/mpl_core_program.so")).unwrap();
        let admin = Keypair::new();
        svm.airdrop(&admin.pubkey(), 100_000_000_000).unwrap();
        let mut e = Env { svm, admin, mints: [Pubkey::default(); 2], wallets: [Keypair::new(), Keypair::new(), Keypair::new(), Keypair::new()], pid: chaindraw::ID, slot: 1000 };
        let _ = e.pid;
        e.set_time(T0);
        e.mints = [e.create_mint(), e.create_mint()];
        for w in 0..4 { for m in 0..2 { let o = e.wallets[w].pubkey(); e.create_ata(&o, m); } }
        e
    }
    fn set_time(&mut self, ts: i64) {
        self.slot += 10;
        let mut c: Clock = self.svm.get_sysvar();
        c.unix_timestamp = ts;
        c.slot = self.slot;
        self.svm.set_sysvar(&c);
        let h = Hash::new_unique();
        self.svm.set_sysvar(&SlotHashes::new(&[(self.slot - 1, h)]));
        self.svm.expire_blockhash();
    }
    fn send(&mut self, ixs: &[Instruction], signers: &[&Keypair]) -> Result<Vec<String>, String> {
        let payer = signers[0].pubkey();
        let tx = Transaction::new_signed_with_payer(ixs, Some(&payer), signers, self.svm.latest_blockhash());
        let r = self.svm.send_transaction(tx);
        self.svm.expire_blockhash();
        match r {
            Ok(m) => Ok(m.logs),
            Err(f) => Err(format!("{:?}\n{}", f.err, f.meta.logs.join("\n"))),
        }
    }
    fn ok(&mut self, ixs: &[Instruction], signers: &[&Keypair]) { if let Err(e) = self.send(ixs, signers) { panic!("tx falhou: {e}"); } }
    fn fail(&mut self, ixs: &[Instruction], signers: &[&Keypair], expect: &str) {
        match self.send(ixs, signers) {
            Ok(_) => panic!("esperava falha '{expect}' mas passou"),
            Err(e) => assert!(e.contains(expect), "esperava '{expect}', obtive:\n{e}"),
        }
    }
    fn create_mint(&mut self) -> Pubkey {
        let m = Keypair::new();
        let rent = self.svm.minimum_balance_for_rent_exemption(spl_token::state::Mint::LEN);
        let a = self.admin.insecure_clone();
        self.ok(&[
            system_instruction::create_account(&a.pubkey(), &m.pubkey(), rent, spl_token::state::Mint::LEN as u64, &spl_token::id()),
            spl_token::instruction::initialize_mint2(&spl_token::id(), &m.pubkey(), &a.pubkey(), None, 6).unwrap(),
        ], &[&a, &m]);
        m.pubkey()
    }
    fn create_ata(&mut self, owner: &Pubkey, m: usize) -> Pubkey {
        let a = self.admin.insecure_clone();
        let mint = self.mints[m];
        self.ok(&[spl_associated_token_account::instruction::create_associated_token_account_idempotent(&a.pubkey(), owner, &mint, &spl_token::id())], &[&a]);
        ata(owner, &mint)
    }
    fn user(&mut self, usd: u64) -> Keypair {
        let u = Keypair::new();
        self.svm.airdrop(&u.pubkey(), 10_000_000_000).unwrap();
        let a = self.admin.insecure_clone();
        for m in 0..2 {
            let t = self.create_ata(&u.pubkey(), m);
            let mint = self.mints[m];
            self.ok(&[spl_token::instruction::mint_to(&spl_token::id(), &mint, &t, &a.pubkey(), &[], usd).unwrap()], &[&a]);
        }
        u
    }
    fn bal(&self, owner: &Pubkey, m: usize) -> u64 {
        let d = self.svm.get_account(&ata(owner, &self.mints[m])).unwrap().data;
        spl_token::state::Account::unpack(&d).unwrap().amount
    }
    fn vault(&self, m: usize) -> u64 { self.bal(&authority_pda(), m) }
    fn round(&self, id: u64) -> Round {
        let d = self.svm.get_account(&round_pda(id)).unwrap().data;
        Round::try_deserialize(&mut d.as_slice()).unwrap()
    }
    fn args(&self) -> ConfigArgs {
        ConfigArgs {
            operator: self.admin.pubkey(),
            reserves: self.wallets[0].pubkey(),
            projects: self.wallets[1].pubkey(),
            legal: self.wallets[2].pubkey(),
            team: self.wallets[3].pubkey(),
            split: Split { prize_bps: 6000, projects_bps: 1000, legal_bps: 1000, team_bps: 1000, reserves_bps: 1000 },
            ticket_price: PRICE,
            max_tickets_per_tx: 10,
            first_draw_ts: T0 + 3 * DAY, // "sexta 20:00"
            period: 7 * DAY,
            close_gap: 2 * 3600,
            claim_window: 90 * DAY,
            paused: false,
        }
    }
    fn init(&mut self) {
        let a = self.admin.insecure_clone();
        let i = Instruction {
            program_id: chaindraw::ID,
            accounts: acc::Initialize {
                admin: a.pubkey(), config: config_pda(), authority: authority_pda(),
                mint0: self.mints[0], mint1: self.mints[1],
                vault0: ata(&authority_pda(), &self.mints[0]), vault1: ata(&authority_pda(), &self.mints[1]),
                token_program0: spl_token::id(), token_program1: spl_token::id(),
                associated_token_program: spl_associated_token_account::id(), system_program: system_program::id(),
            }.to_account_metas(None),
            data: ix::Initialize { args: self.args() }.data(),
        };
        self.ok(&[i], &[&a]);
        let j = Instruction { program_id: chaindraw::ID, accounts: acc::InitJackpot { payer: a.pubkey(), jackpot: jackpot_pda(), system_program: system_program::id() }.to_account_metas(None), data: ix::InitJackpot {}.data() };
        self.ok(&[j], &[&a]);
    }
    fn jackpot(&self) -> [u64; 2] {
        let d = self.svm.get_account(&jackpot_pda()).unwrap().data;
        Jackpot::try_deserialize(&mut d.as_slice()).unwrap().carry
    }
    fn open_round(&mut self, current: u64) {
        let a = self.admin.insecure_clone();
        let i = Instruction {
            program_id: chaindraw::ID,
            accounts: acc::OpenRound {
                payer: a.pubkey(), config: config_pda(),
                prev_round: if current == 0 { None } else { Some(round_pda(current)) },
                round: round_pda(current + 1), system_program: system_program::id(),
            }.to_account_metas(None),
            data: ix::OpenRound {}.data(),
        };
        self.ok(&[i], &[&a]);
    }
    fn create_page_ix(&self, rid: u64, idx: u32) -> Instruction {
        Instruction {
            program_id: chaindraw::ID,
            accounts: acc::CreatePage { payer: self.admin.pubkey(), round: round_pda(rid), page: page_pda(rid, idx), system_program: system_program::id() }.to_account_metas(None),
            data: ix::CreatePage { round_id: rid }.data(),
        }
    }
    fn buy_ix(&self, rid: u64, page: u32, buyer: &Pubkey, m: usize, codes: Vec<[u8; 5]>, discount: Option<(Pubkey, u16)>) -> Instruction {
        Instruction {
            program_id: chaindraw::ID,
            accounts: acc::BuyTickets {
                buyer: *buyer, config: config_pda(), round: round_pda(rid), page: page_pda(rid, page),
                mint: self.mints[m], buyer_ata: ata(buyer, &self.mints[m]), authority: authority_pda(),
                vault: ata(&authority_pda(), &self.mints[m]), token_program: spl_token::id(),
                discount_asset: discount.map(|d| d.0), tier: discount.map(|d| tier_pda(d.1)),
            }.to_account_metas(None),
            data: ix::BuyTickets { round_id: rid, mint_idx: m as u8, codes }.data(),
        }
    }
    fn buy(&mut self, rid: u64, page: u32, u: &Keypair, m: usize, codes: &[&str]) {
        let i = self.buy_ix(rid, page, &u.pubkey(), m, codes.iter().map(|c| code(c)).collect(), None);
        self.ok(&[i], &[u]);
    }
    fn close_ix(&self, rid: u64) -> Instruction {
        Instruction { program_id: chaindraw::ID, accounts: acc::CloseRound { round: round_pda(rid), slot_hashes: sysvar::slot_hashes::id() }.to_account_metas(None), data: ix::CloseRound { round_id: rid }.data() }
    }
    fn orao_addr(seed: &[u8; 32]) -> Pubkey { Pubkey::find_program_address(&[b"orao-vrf-randomness-request", seed], &ORAO_VRF_ID).0 }
    /// Simula a resposta do ORAO: conta RandomnessV2 preenchida que produz exatamente `want`.
    fn orao_fulfill(&mut self, seed: [u8; 32], want: &str, fulfilled: bool) -> Pubkey {
        use sha2::{Digest, Sha256};
        let mut d = Sha256::digest(b"account:RandomnessV2")[..8].to_vec();
        d.push(if fulfilled { 1 } else { 0 });
        d.extend_from_slice(&[7u8; 32]); // client
        d.extend_from_slice(&seed);
        let mut rnd = [0u8; 64];
        for (i, ch) in want.bytes().enumerate() {
            let idx = ALPHABET.iter().position(|b| *b == ch).unwrap() as u64;
            let v = idx + 36 * (1234567 + i as u64 * 99991); // ≡ idx (mod 36)
            rnd[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
        }
        rnd[63] = 0xAB;
        d.extend_from_slice(&rnd);
        let addr = Self::orao_addr(&seed);
        self.svm.set_account(addr, Account { lamports: 10_000_000, data: d, owner: ORAO_VRF_ID, executable: false, rent_epoch: 0 }).unwrap();
        addr
    }
    fn reveal_ix(&self, rid: u64, randomness: Pubkey) -> Instruction {
        Instruction { program_id: chaindraw::ID, accounts: acc::Reveal { round: round_pda(rid), randomness }.to_account_metas(None), data: ix::Reveal { round_id: rid }.data() }
    }
    fn settle_ix(&self, rid: u64, idx: u32) -> Instruction {
        Instruction { program_id: chaindraw::ID, accounts: acc::SettlePage { round: round_pda(rid), page: page_pda(rid, idx) }.to_account_metas(None), data: ix::SettlePage { round_id: rid, index: idx }.data() }
    }
    fn finalize_ix(&self, rid: u64, m: usize) -> Instruction {
        let mint = self.mints[m];
        Instruction {
            program_id: chaindraw::ID,
            accounts: acc::Finalize {
                config: config_pda(), round: round_pda(rid), jackpot: jackpot_pda(), mint, authority: authority_pda(), vault: ata(&authority_pda(), &mint),
                reserves_ata: ata(&self.wallets[0].pubkey(), &mint), projects_ata: ata(&self.wallets[1].pubkey(), &mint),
                legal_ata: ata(&self.wallets[2].pubkey(), &mint), team_ata: ata(&self.wallets[3].pubkey(), &mint),
                token_program: spl_token::id(),
            }.to_account_metas(None),
            data: ix::Finalize { round_id: rid, mint_idx: m as u8 }.data(),
        }
    }
    fn claim_ix(&self, rid: u64, page: u32, entry: u32, m: usize, owner: &Pubkey) -> Instruction {
        let mint = self.mints[m];
        Instruction {
            program_id: chaindraw::ID,
            accounts: acc::Claim { config: config_pda(), round: round_pda(rid), page: page_pda(rid, page), mint, authority: authority_pda(), vault: ata(&authority_pda(), &mint), owner_ata: ata(owner, &mint), token_program: spl_token::id() }.to_account_metas(None),
            data: ix::Claim { round_id: rid, page_index: page, entry, mint_idx: m as u8 }.data(),
        }
    }
    fn sweep_ix(&self, rid: u64, m: usize) -> Instruction {
        let mint = self.mints[m];
        Instruction {
            program_id: chaindraw::ID,
            accounts: acc::Sweep { config: config_pda(), round: round_pda(rid), mint, authority: authority_pda(), vault: ata(&authority_pda(), &mint), reserves_ata: ata(&self.wallets[0].pubkey(), &mint), token_program: spl_token::id() }.to_account_metas(None),
            data: ix::SweepUnclaimed { round_id: rid, mint_idx: m as u8 }.data(),
        }
    }
    fn close_page_ix(&self, rid: u64, idx: u32) -> Instruction {
        Instruction { program_id: chaindraw::ID, accounts: acc::ClosePage { payer: self.admin.pubkey(), round: round_pda(rid), page: page_pda(rid, idx) }.to_account_metas(None), data: ix::ClosePage { round_id: rid, index: idx }.data() }
    }
    /// fecha → ORAO → revela → conta todas as páginas → distribui as duas moedas
    fn draw(&mut self, rid: u64, want: &str) {
        let a = self.admin.insecure_clone();
        let r = self.round(rid);
        self.set_time(r.close_ts + 60);
        let c = self.close_ix(rid);
        self.ok(&[c], &[&a]);
        let r = self.round(rid);
        self.set_time(r.draw_ts + 30);
        let acc = self.orao_fulfill(r.seed, want, true);
        let i = self.reveal_ix(rid, acc);
        self.ok(&[i], &[&a]);
        assert_eq!(&self.round(rid).code, want.as_bytes());
        for p in 0..r.pages { let i = self.settle_ix(rid, p); self.ok(&[i], &[&a]); }
        for m in 0..2 { let i = self.finalize_ix(rid, m); self.ok(&[i], &[&a]); }
        assert_eq!(self.round(rid).status, chaindraw::STATUS_FINALIZED);
    }
}

fn setup_round() -> Env {
    let mut e = Env::new();
    e.init();
    e.open_round(0);
    let p = e.create_page_ix(1, 0);
    let a = e.admin.insecure_clone();
    e.ok(&[p], &[&a]);
    e
}

// -----------------------------------------------------------------------------
#[test]
fn cinco_de_cinco_dois_vencedores_e_4_de_5_nao_recebe() {
    let mut e = setup_round();
    let (a, b, c, d) = (e.user(100 * PRICE), e.user(100 * PRICE), e.user(100 * PRICE), e.user(100 * PRICE));
    e.buy(1, 0, &a, 0, &["ABC12", "QWERT"]);      // USDC
    e.buy(1, 0, &b, 1, &["ABC12"]);               // USDT
    e.buy(1, 0, &c, 0, &["ABC19"]);               // 4/5 → não recebe porque há 5/5
    e.buy(1, 0, &d, 1, &["ZZZZZ", "Y1Y1Y", "00000"]);
    let r = e.round(1);
    assert_eq!(r.tickets, 7);
    assert_eq!(r.pot, [3 * PRICE, 4 * PRICE]);
    assert_eq!(e.vault(0), 3 * PRICE);

    e.draw(1, "ABC12");
    let r = e.round(1);
    assert_eq!((r.n5, r.n4, r.winner_tier, r.winners), (2, 1, 5, 2));
    // 60% de cada pote dividido por 2
    assert_eq!(r.per_winner, [900_000, 1_200_000]);
    // carteiras: 10% cada
    for w in 1..4 { assert_eq!(e.bal(&e.wallets[w].pubkey(), 0), 300_000); assert_eq!(e.bal(&e.wallets[w].pubkey(), 1), 400_000); }
    assert_eq!(e.bal(&e.wallets[0].pubkey(), 0), 300_000);
    // vencedores recebem as duas moedas
    let adm = e.admin.insecure_clone();
    let before = (e.bal(&a.pubkey(), 0), e.bal(&a.pubkey(), 1));
    for m in 0..2 { let i = e.claim_ix(1, 0, 0, m, &a.pubkey()); e.ok(&[i], &[&adm]); }
    assert_eq!(e.bal(&a.pubkey(), 0) - before.0, 900_000);
    assert_eq!(e.bal(&a.pubkey(), 1) - before.1, 1_200_000);
    for m in 0..2 { let i = e.claim_ix(1, 0, 2, m, &b.pubkey()); e.ok(&[i], &[&adm]); }
    // tudo pago → cofre vazio
    assert_eq!(e.vault(0), 0);
    assert_eq!(e.vault(1), 0);
    // não pode receber duas vezes
    let i = e.claim_ix(1, 0, 0, 0, &a.pubkey());
    e.fail(&[i], &[&adm], "AlreadyClaimed");
    // 4/5 não recebe
    let i = e.claim_ix(1, 0, 3, 0, &c.pubkey());
    e.fail(&[i], &[&adm], "NotAWinner");
    // não pode pagar para a carteira de outra pessoa
    let i = e.claim_ix(1, 0, 2, 0, &a.pubkey());
    e.fail(&[i], &[&adm], "AlreadyClaimed");
}

#[test]
fn quatro_de_cinco_divide_metade_resto_reservas() {
    let mut e = setup_round();
    let (a, b) = (e.user(100 * PRICE), e.user(100 * PRICE));
    e.buy(1, 0, &a, 0, &["ABC12", "ABC19"]);
    e.buy(1, 0, &b, 0, &["XBC13", "ZZZZZ"]);
    e.draw(1, "ABC13"); // ABC12 e ABC19 têm 4/5; XBC13 tem 4/5; ZZZZZ nada
    let r = e.round(1);
    assert_eq!((r.n5, r.n4, r.winner_tier, r.winners), (0, 3, 4, 3));
    // pote 4 USDC: prémio 2.4 → metade 1.2 / 3 = 0.4 cada; reservas 10% (0.4) + 1.2
    assert_eq!(r.per_winner[0], 400_000);
    assert_eq!(e.bal(&e.wallets[0].pubkey(), 0), 400_000 + 1_200_000);
    let adm = e.admin.insecure_clone();
    for (owner, entry) in [(a.pubkey(), 0u32), (a.pubkey(), 1), (b.pubkey(), 2)] {
        let i = e.claim_ix(1, 0, entry, 0, &owner); e.ok(&[i], &[&adm]);
    }
    assert_eq!(e.vault(0), 0);
}

#[test]
fn sem_vencedor_premio_acumula_para_a_semana_seguinte() {
    let mut e = setup_round();
    let a = e.user(100 * PRICE);
    e.buy(1, 0, &a, 1, &["AAAAA", "BBBBB", "CCCCC"]);
    e.draw(1, "Z9Z9Z");
    let r = e.round(1);
    assert_eq!(r.winner_tier, 0);
    assert_eq!(e.bal(&e.wallets[0].pubkey(), 1), 300_000);    // reservas: só os seus 10%
    assert_eq!(e.jackpot(), [0, 1_800_000]);                   // 60% de 3 USDT acumulam
    assert_eq!(e.vault(1), 1_800_000);                         // e ficam no cofre
    // semana 2: também sem vencedor (e só 4/5 não leva o acumulado)
    e.open_round(1);
    let r2 = e.round(2);
    assert_eq!(r2.draw_ts, r.draw_ts + 7 * DAY);
    let adm = e.admin.insecure_clone();
    let p = e.create_page_ix(2, 0); e.ok(&[p], &[&adm]);
    let b = e.user(100 * PRICE);
    e.buy(2, 0, &b, 1, &["ABC19"]);
    e.draw(2, "ABC12"); // 4/5: leva metade do prémio da semana; o acumulado mantém-se
    let r2 = e.round(2);
    assert_eq!((r2.winner_tier, r2.per_winner[1]), (4, 300_000));
    assert_eq!(e.jackpot(), [0, 1_800_000]);
    // semana 3: 5/5 leva o prémio da semana + o acumulado
    e.open_round(2);
    let p = e.create_page_ix(3, 0); e.ok(&[p], &[&adm]);
    let c = e.user(100 * PRICE);
    e.buy(3, 0, &c, 1, &["WIN55", "LOSE1"]);
    e.draw(3, "WIN55");
    let r3 = e.round(3);
    assert_eq!((r3.winner_tier, r3.winners), (5, 1));
    assert_eq!(r3.per_winner[1], 1_200_000 + 1_800_000); // 60% de 2 + 1.8 acumulado
    assert_eq!(e.jackpot(), [0, 0]);
    let before = e.bal(&c.pubkey(), 1);
    let i = e.claim_ix(3, 0, 0, 1, &c.pubkey()); e.ok(&[i], &[&adm]);
    assert_eq!(e.bal(&c.pubkey(), 1) - before, 3_000_000);
    let i = e.claim_ix(2, 0, 0, 1, &b.pubkey()); e.ok(&[i], &[&adm]);
    assert_eq!(e.vault(1), 0); // tudo pago, nada fica preso no cofre
}

#[test]
fn vendas_e_sorteio_respeitam_horarios() {
    let mut e = setup_round();
    let a = e.user(100 * PRICE);
    let adm = e.admin.insecure_clone();
    let r = e.round(1);
    assert_eq!(r.draw_ts, T0 + 3 * DAY);
    assert_eq!(r.close_ts, T0 + 3 * DAY - 7200);
    // fechar antes do tempo → falha
    let c = e.close_ix(1);
    e.fail(&[c.clone()], &[&adm], "TooEarly");
    e.buy(1, 0, &a, 0, &["HELLO"]);
    // depois das 18:00 já não vende
    e.set_time(r.close_ts);
    let i = e.buy_ix(1, 0, &a.pubkey(), 0, vec![code("LATE1")], None);
    e.fail(&[i], &[&a], "SalesClosed");
    e.ok(&[c], &[&adm]);
    let r = e.round(1);
    // revelar antes das 20:00 → falha
    let acc = e.orao_fulfill(r.seed, "HELLO", true);
    let i = e.reveal_ix(1, acc);
    e.fail(&[i.clone()], &[&adm], "TooEarly");
    e.set_time(r.draw_ts);
    // ORAO ainda pendente → falha
    let acc = e.orao_fulfill(r.seed, "HELLO", false);
    let i2 = e.reveal_ix(1, acc);
    e.fail(&[i2], &[&adm], "RandomnessNotReady");
    // conta ORAO de outra seed → falha
    let fake = e.orao_fulfill([9u8; 32], "HELLO", true);
    let i3 = e.reveal_ix(1, fake);
    e.fail(&[i3], &[&adm], "WrongRandomnessAccount");
    // conta falsa (dono errado) no endereço certo → falha
    let addr = Env::orao_addr(&r.seed);
    e.svm.set_account(addr, Account { lamports: 1_000_000, data: vec![0; 200], owner: system_program::id(), executable: false, rent_epoch: 0 }).unwrap();
    e.fail(&[i.clone()], &[&adm], "RandomnessNotReady");
    e.orao_fulfill(r.seed, "HELLO", true);
    e.ok(&[i], &[&adm]);
    // distribuir antes de contar páginas → falha
    let f = e.finalize_ix(1, 0);
    e.fail(&[f], &[&adm], "NotAllSettled");
}

#[test]
fn codigos_invalidos_e_limites() {
    let mut e = setup_round();
    let a = e.user(100 * PRICE);
    let i = e.buy_ix(1, 0, &a.pubkey(), 0, vec![*b"abc12"], None);
    e.fail(&[i], &[&a], "InvalidCode");
    let i = e.buy_ix(1, 0, &a.pubkey(), 0, vec![*b"AB-12"], None);
    e.fail(&[i], &[&a], "InvalidCode");
    let i = e.buy_ix(1, 0, &a.pubkey(), 0, vec![code("AAAAA"); 11], None);
    e.fail(&[i], &[&a], "InvalidTicketCount");
    let pobre = e.user(PRICE / 2);
    let i = e.buy_ix(1, 0, &pobre.pubkey(), 0, vec![code("AAAAA")], None);
    e.fail(&[i], &[&pobre], "insufficient funds");
    // não deixa criar página nova enquanto a atual não está cheia
    let adm = e.admin.insecure_clone();
    let p = e.create_page_ix(1, 1);
    e.fail(&[p], &[&adm], "PageNotFull");
}

#[test]
fn varias_paginas_250_bilhetes() {
    let mut e = setup_round();
    let adm = e.admin.insecure_clone();
    let a = e.user(1000 * PRICE);
    // 12 transações de 10 = 120 → ainda não pode pré-criar a página 1
    for k in 0..12 { let codes: Vec<String> = (0..10).map(|j| format!("A{:04}", k * 10 + j)).collect(); let c: Vec<&str> = codes.iter().map(|s| s.as_str()).collect(); e.buy(1, 0, &a, 0, &c); }
    let p = e.create_page_ix(1, 1);
    e.ok(&[p], &[&adm]); // faltam 120 → já pode
    let p2 = e.create_page_ix(1, 2);
    e.fail(&[p2], &[&adm], "PageNotFull"); // mas não a 2
    // mais 12 transações de 10 = 240 (página 0 cheia)
    for k in 12..24 { let codes: Vec<String> = (0..10).map(|j| format!("A{:04}", k * 10 + j)).collect(); let c: Vec<&str> = codes.iter().map(|s| s.as_str()).collect(); e.buy(1, 0, &a, 0, &c); }
    // página 0 cheia → falha
    let i = e.buy_ix(1, 0, &a.pubkey(), 0, vec![code("WIN99")], None);
    e.fail(&[i], &[&a], "WrongPage");
    // comprar na página 1 antes de a 0 encher não é possível (testado acima pela ordem)
    let b = e.user(100 * PRICE);
    e.buy(1, 1, &b, 1, &["WIN99", "WIN98"]);
    assert_eq!(e.round(1).tickets, 242);
    e.draw(1, "WIN99");
    let r = e.round(1);
    assert_eq!((r.n5, r.n4), (1, 1)); // WIN98 tem 4/5 mas há 5/5
    // prémio: 60% de 240 USDC e 60% de 2 USDT
    assert_eq!(r.per_winner, [144_000_000, 1_200_000]);
    for m in 0..2 { let i = e.claim_ix(1, 1, 0, m, &b.pubkey()); e.ok(&[i], &[&adm]); }
    assert_eq!(e.vault(0), 0);
    assert_eq!(e.vault(1), 0);
    // fechar páginas devolve o rent
    let before = e.svm.get_balance(&adm.pubkey()).unwrap();
    for p in 0..2 { let i = e.close_page_ix(1, p); e.ok(&[i], &[&adm]); }
    assert!(e.svm.get_balance(&adm.pubkey()).unwrap() > before);
}

#[test]
fn premio_nao_reclamado_vai_para_reservas_depois_do_prazo() {
    let mut e = setup_round();
    let adm = e.admin.insecure_clone();
    let a = e.user(100 * PRICE);
    e.buy(1, 0, &a, 0, &["LUCKY"]);
    e.draw(1, "LUCKY");
    // não pode fechar a página com prémio por pagar
    let i = e.close_page_ix(1, 0);
    e.fail(&[i], &[&adm], "UnclaimedPrizes");
    let s = e.sweep_ix(1, 0);
    e.fail(&[s.clone()], &[&adm], "TooEarly");
    let r = e.round(1);
    e.set_time(r.finalized_ts + 91 * DAY);
    let i = e.claim_ix(1, 0, 0, 0, &a.pubkey());
    e.fail(&[i], &[&adm], "ClaimExpired");
    let res_before = e.bal(&e.wallets[0].pubkey(), 0);
    e.ok(&[s], &[&adm]);
    assert_eq!(e.bal(&e.wallets[0].pubkey(), 0) - res_before, 600_000);
    let s1 = e.sweep_ix(1, 1);
    e.ok(&[s1], &[&adm]);
    assert_eq!(e.vault(0), 0);
    let i = e.close_page_ix(1, 0);
    e.ok(&[i], &[&adm]);
}

#[test]
fn ronda_vazia_fecha_e_abre_a_seguinte() {
    let mut e = Env::new();
    e.init();
    e.open_round(0);
    let adm = e.admin.insecure_clone();
    // não abre outra enquanto a atual está aberta
    let i = Instruction { program_id: chaindraw::ID, accounts: acc::OpenRound { payer: adm.pubkey(), config: config_pda(), prev_round: Some(round_pda(1)), round: round_pda(2), system_program: system_program::id() }.to_account_metas(None), data: ix::OpenRound {}.data() };
    e.fail(&[i], &[&adm], "PrevRoundOpen");
    let r = e.round(1);
    e.set_time(r.close_ts + 1);
    let c = e.close_ix(1);
    e.ok(&[c], &[&adm]);
    assert_eq!(e.round(1).status, chaindraw::STATUS_FINALIZED);
    e.open_round(1);
    assert_eq!(e.round(2).id, 2);
}

#[test]
fn reroll_so_se_orao_nao_respondeu() {
    let mut e = setup_round();
    let adm = e.admin.insecure_clone();
    let a = e.user(100 * PRICE);
    e.buy(1, 0, &a, 0, &["AAAAA"]);
    let r = e.round(1);
    e.set_time(r.close_ts + 1);
    let c = e.close_ix(1);
    e.ok(&[c], &[&adm]);
    let r = e.round(1);
    let addr = Env::orao_addr(&r.seed);
    let reroll = |e: &Env, adm: &Pubkey| Instruction {
        program_id: chaindraw::ID,
        accounts: acc::RerollSeed { admin: *adm, config: config_pda(), round: round_pda(1), randomness: addr, slot_hashes: sysvar::slot_hashes::id() }.to_account_metas(None),
        data: ix::RerollSeed { round_id: 1 }.data(),
    };
    let _ = &e;
    e.set_time(r.draw_ts + DAY + 1);
    // ORAO respondeu → não deixa trocar
    e.orao_fulfill(r.seed, "AAAAA", true);
    let i = reroll(&e, &adm.pubkey());
    e.fail(&[i], &[&adm], "AlreadyFulfilled");
    // ORAO não respondeu → troca a seed
    e.orao_fulfill(r.seed, "AAAAA", false);
    let i = reroll(&e, &adm.pubkey());
    e.ok(&[i], &[&adm]);
    assert_ne!(e.round(1).seed, r.seed);
    // não-admin não pode
    let x = e.user(0);
    let i = reroll(&e, &x.pubkey());
    e.fail(&[i], &[&x], "Unauthorized");
}

#[test]
fn nfts_supporter_desconto_e_transferencia() {
    let mut e = setup_round();
    let adm = e.admin.insecure_clone();
    // Cria nível "Rei" (5%, 50 USDT) e especial "Pai Natal" (10%)
    let mut tiers = vec![];
    for (id, name, price, bps) in [(3u16, "Supporter Rei", 50 * PRICE, 500u16), (100, "Pai Natal", 15 * PRICE, 1000)] {
        let col = Keypair::new();
        let i = Instruction {
            program_id: chaindraw::ID,
            accounts: acc::CreateTier { admin: adm.pubkey(), config: config_pda(), tier: tier_pda(id), collection: col.pubkey(), authority: authority_pda(), mpl_core: MPL_CORE_ID, system_program: system_program::id() }.to_account_metas(None),
            data: ix::CreateTier { id, args: TierArgs { name: name.into(), uri: "https://exemplo.pt/nft.json".into(), price, discount_bps: bps, max_supply: 2, active: true } }.data(),
        };
        e.ok(&[i], &[&adm, &col]);
        tiers.push((id, col.pubkey()));
    }
    let a = e.user(1000 * PRICE);
    let team0 = e.bal(&e.wallets[3].pubkey(), 1);
    let mint_nft = |e: &Env, u: &Pubkey, tier: (u16, Pubkey), asset: &Pubkey, m: usize| Instruction {
        program_id: chaindraw::ID,
        accounts: acc::MintSupporter {
            buyer: *u, config: config_pda(), tier: tier_pda(tier.0), collection: tier.1, asset: *asset, authority: authority_pda(),
            mint: e.mints[m], buyer_ata: ata(u, &e.mints[m]), team_ata: ata(&e.wallets[3].pubkey(), &e.mints[m]),
            token_program: spl_token::id(), mpl_core: MPL_CORE_ID, system_program: system_program::id(),
        }.to_account_metas(None),
        data: ix::MintSupporter { id: tier.0, mint_idx: m as u8 }.data(),
    };
    let asset = Keypair::new();
    let i = mint_nft(&e, &a.pubkey(), tiers[0], &asset.pubkey(), 1);
    e.ok(&[i], &[&a, &asset]);
    assert_eq!(e.bal(&e.wallets[3].pubkey(), 1) - team0, 50 * PRICE); // pagamento vai para a equipa
    let nft = e.svm.get_account(&asset.pubkey()).unwrap();
    assert_eq!(nft.owner, MPL_CORE_ID);
    assert_eq!(&nft.data[1..33], a.pubkey().as_ref());

    // compra com desconto de 5%: 3 bilhetes = 2.85
    let v0 = e.vault(0);
    let i = e.buy_ix(1, 0, &a.pubkey(), 0, vec![code("REI01"), code("REI02"), code("REI03")], Some((asset.pubkey(), 3)));
    e.ok(&[i], &[&a]);
    assert_eq!(e.vault(0) - v0, 2_850_000);
    // NFT de um nível com o "tier" de outro (Pai Natal 10%) → recusa
    let i = e.buy_ix(1, 0, &a.pubkey(), 0, vec![code("HACK1")], Some((asset.pubkey(), 100)));
    e.fail(&[i], &[&a], "InvalidSupporter");
    // outra pessoa a usar o NFT do A → recusa
    let b = e.user(100 * PRICE);
    let i = e.buy_ix(1, 0, &b.pubkey(), 0, vec![code("HACK2")], Some((asset.pubkey(), 3)));
    e.fail(&[i], &[&b], "InvalidSupporter");
    // A vende/transfere o NFT ao B (Metaplex Core TransferV1) → o desconto passa para o B
    let tr = Instruction {
        program_id: MPL_CORE_ID,
        accounts: vec![
            AccountMeta::new(asset.pubkey(), false), AccountMeta::new_readonly(tiers[0].1, false),
            AccountMeta::new(a.pubkey(), true), AccountMeta::new_readonly(a.pubkey(), true),
            AccountMeta::new_readonly(b.pubkey(), false), AccountMeta::new_readonly(MPL_CORE_ID, false), AccountMeta::new_readonly(MPL_CORE_ID, false),
        ],
        data: vec![14, 0],
    };
    e.ok(&[tr], &[&a]);
    let v0 = e.vault(1);
    let i = e.buy_ix(1, 0, &b.pubkey(), 1, vec![code("BOB01")], Some((asset.pubkey(), 3)));
    e.ok(&[i], &[&b]);
    assert_eq!(e.vault(1) - v0, 950_000);
    let i = e.buy_ix(1, 0, &a.pubkey(), 0, vec![code("AAA01")], Some((asset.pubkey(), 3)));
    e.fail(&[i], &[&a], "InvalidSupporter");
    // Pai Natal: 10% de desconto
    let santa = Keypair::new();
    let i = mint_nft(&e, &a.pubkey(), tiers[1], &santa.pubkey(), 0);
    e.ok(&[i], &[&a, &santa]);
    let v0 = e.vault(0);
    let i = e.buy_ix(1, 0, &a.pubkey(), 0, vec![code("NATAL")], Some((santa.pubkey(), 100)));
    e.ok(&[i], &[&a]);
    assert_eq!(e.vault(0) - v0, 900_000);
    // limite de 2 unidades por nível
    let x2 = Keypair::new();
    let i = mint_nft(&e, &a.pubkey(), tiers[0], &x2.pubkey(), 0);
    e.ok(&[i], &[&a, &x2]);
    let x3 = Keypair::new();
    let i = mint_nft(&e, &a.pubkey(), tiers[0], &x3.pubkey(), 0);
    e.fail(&[i], &[&a, &x3], "SoldOut");
    // NFT falso (conta com o mesmo formato mas não é do Metaplex Core) → recusa
    let fake = Pubkey::new_unique();
    let mut d = nft.data.clone();
    d[1..33].copy_from_slice(b.pubkey().as_ref());
    e.svm.set_account(fake, Account { lamports: 10_000_000, data: d, owner: system_program::id(), executable: false, rent_epoch: 0 }).unwrap();
    let i = e.buy_ix(1, 0, &b.pubkey(), 0, vec![code("FAKE1")], Some((fake, 3)));
    e.fail(&[i], &[&b], "InvalidSupporter");
    // não-admin não pode criar níveis
    let col = Keypair::new();
    let i = Instruction {
        program_id: chaindraw::ID,
        accounts: acc::CreateTier { admin: b.pubkey(), config: config_pda(), tier: tier_pda(7), collection: col.pubkey(), authority: authority_pda(), mpl_core: MPL_CORE_ID, system_program: system_program::id() }.to_account_metas(None),
        data: ix::CreateTier { id: 7, args: TierArgs { name: "X".into(), uri: "".into(), price: 1, discount_bps: 5000, max_supply: 0, active: true } }.data(),
    };
    e.fail(&[i], &[&b, &col], "Unauthorized");
}

#[test]
fn admin_nao_consegue_mexer_na_divisao_de_uma_ronda_aberta() {
    let mut e = setup_round();
    let adm = e.admin.insecure_clone();
    let a = e.user(100 * PRICE);
    e.buy(1, 0, &a, 0, &["AAAAA"]);
    // admin muda a divisão para 0% prémio / 100% equipa a meio da ronda
    let mut args = e.args();
    args.split = Split { prize_bps: 0, projects_bps: 0, legal_bps: 0, team_bps: 10000, reserves_bps: 0 };
    let i = Instruction { program_id: chaindraw::ID, accounts: acc::AdminOnly { admin: adm.pubkey(), config: config_pda() }.to_account_metas(None), data: ix::UpdateConfig { args }.data() };
    e.ok(&[i], &[&adm]);
    e.draw(1, "AAAAA");
    // a ronda usa a divisão do momento em que abriu
    assert_eq!(e.round(1).per_winner[0], 600_000);
    // percentagens que não somam 100% → recusa
    let mut bad = e.args();
    bad.split.prize_bps = 7000;
    let i = Instruction { program_id: chaindraw::ID, accounts: acc::AdminOnly { admin: adm.pubkey(), config: config_pda() }.to_account_metas(None), data: ix::UpdateConfig { args: bad }.data() };
    e.fail(&[i], &[&adm], "InvalidSplit");
}

fn listing_pda(asset: &Pubkey) -> Pubkey { pda(&[b"listing", asset.as_ref()]) }

#[test]
fn community_shop_venda_sem_comissao_e_limite_so_baixa() {
    let mut e = setup_round();
    let adm = e.admin.insecure_clone();
    let col = Keypair::new();
    let targs = |max: u32| TierArgs { name: "Classic".into(), uri: "https://x/nft.json".into(), price: 10 * PRICE, discount_bps: 100, max_supply: max, active: true };
    let i = Instruction {
        program_id: chaindraw::ID,
        accounts: acc::CreateTier { admin: adm.pubkey(), config: config_pda(), tier: tier_pda(1), collection: col.pubkey(), authority: authority_pda(), mpl_core: MPL_CORE_ID, system_program: system_program::id() }.to_account_metas(None),
        data: ix::CreateTier { id: 1, args: targs(2000) }.data(),
    };
    e.ok(&[i], &[&adm, &col]);
    // limite só baixa
    let upd = |max: u32| Instruction { program_id: chaindraw::ID, accounts: acc::UpdateTier { admin: adm.pubkey(), config: config_pda(), tier: tier_pda(1) }.to_account_metas(None), data: ix::UpdateTier { id: 1, args: targs(max) }.data() };
    e.fail(&[upd(2001)], &[&adm], "SupplyCanOnlyDecrease");
    e.fail(&[upd(0)], &[&adm], "SupplyCanOnlyDecrease");
    e.ok(&[upd(1500)], &[&adm]);

    let a = e.user(100 * PRICE);
    let b = e.user(100 * PRICE);
    let asset = Keypair::new();
    let i = Instruction {
        program_id: chaindraw::ID,
        accounts: acc::MintSupporter {
            buyer: a.pubkey(), config: config_pda(), tier: tier_pda(1), collection: col.pubkey(), asset: asset.pubkey(), authority: authority_pda(),
            mint: e.mints[0], buyer_ata: ata(&a.pubkey(), &e.mints[0]), team_ata: ata(&e.wallets[3].pubkey(), &e.mints[0]),
            token_program: spl_token::id(), mpl_core: MPL_CORE_ID, system_program: system_program::id(),
        }.to_account_metas(None),
        data: ix::MintSupporter { id: 1, mint_idx: 0 }.data(),
    };
    e.ok(&[i], &[&a, &asset]);
    let owner_of = |e: &Env| Pubkey::try_from(&e.svm.get_account(&asset.pubkey()).unwrap().data[1..33]).unwrap();

    let list = |seller: &Pubkey, price: u64| Instruction {
        program_id: chaindraw::ID,
        accounts: acc::ListSupporter { seller: *seller, config: config_pda(), tier: tier_pda(1), asset: asset.pubkey(), collection: col.pubkey(), listing: listing_pda(&asset.pubkey()), mpl_core: MPL_CORE_ID, system_program: system_program::id() }.to_account_metas(None),
        data: ix::ListSupporter { id: 1, price }.data(),
    };
    // B não pode vender o NFT do A
    e.fail(&[list(&b.pubkey(), 5 * PRICE)], &[&b], "InvalidSupporter");
    // A põe à venda por 25 → o NFT fica em escrow
    e.ok(&[list(&a.pubkey(), 25 * PRICE)], &[&a]);
    assert_eq!(owner_of(&e), listing_pda(&asset.pubkey()));
    // enquanto está à venda, o A já não tem o desconto
    let i = e.buy_ix(1, 0, &a.pubkey(), 0, vec![code("AAAA1")], Some((asset.pubkey(), 1)));
    e.fail(&[i], &[&a], "InvalidSupporter");
    // cancelar: só o vendedor
    let cancel = |seller: &Pubkey| Instruction {
        program_id: chaindraw::ID,
        accounts: acc::CancelListing { seller: *seller, listing: listing_pda(&asset.pubkey()), asset: asset.pubkey(), collection: col.pubkey(), mpl_core: MPL_CORE_ID, system_program: system_program::id() }.to_account_metas(None),
        data: ix::CancelListing {}.data(),
    };
    e.fail(&[cancel(&b.pubkey())], &[&b], "WrongOwner");
    e.ok(&[cancel(&a.pubkey())], &[&a]);
    assert_eq!(owner_of(&e), a.pubkey());
    assert!(e.svm.get_account(&listing_pda(&asset.pubkey())).map(|x| x.lamports == 0).unwrap_or(true));
    // volta a pôr à venda e o B compra em USDT
    e.ok(&[list(&a.pubkey(), 25 * PRICE)], &[&a]);
    let mints = e.mints.clone();
    let buy = |max: u64, m: usize| Instruction {
        program_id: chaindraw::ID,
        accounts: acc::BuyListing {
            buyer: b.pubkey(), config: config_pda(), listing: listing_pda(&asset.pubkey()), seller: a.pubkey(), asset: asset.pubkey(), collection: col.pubkey(),
            mint: mints[m], buyer_ata: ata(&b.pubkey(), &mints[m]), seller_ata: ata(&a.pubkey(), &mints[m]),
            token_program: spl_token::id(), mpl_core: MPL_CORE_ID, system_program: system_program::id(),
        }.to_account_metas(None),
        data: ix::BuyListing { mint_idx: m as u8, max_price: max }.data(),
    };
    e.fail(&[buy(20 * PRICE, 1)], &[&b], "PriceChanged");
    let (a0, b0, t0) = (e.bal(&a.pubkey(), 1), e.bal(&b.pubkey(), 1), e.bal(&e.wallets[3].pubkey(), 1));
    e.ok(&[buy(25 * PRICE, 1)], &[&b]);
    assert_eq!(e.bal(&a.pubkey(), 1) - a0, 25 * PRICE); // vendedor recebe tudo
    assert_eq!(b0 - e.bal(&b.pubkey(), 1), 25 * PRICE);
    assert_eq!(e.bal(&e.wallets[3].pubkey(), 1), t0);   // equipa não recebe comissão
    assert_eq!(owner_of(&e), b.pubkey());
    // o desconto passou para o B
    let v0 = e.vault(0);
    let i = e.buy_ix(1, 0, &b.pubkey(), 0, vec![code("BBBB1")], Some((asset.pubkey(), 1)));
    e.ok(&[i], &[&b]);
    assert_eq!(e.vault(0) - v0, 990_000);
}

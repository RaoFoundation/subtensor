# The rails pilot: runbook

The pilot is a test of the canonical rails with real money and small caps.
It is **TEST / unofficial**: it is not the official deployment, and its tokens have no
value outside the test.

- The side of Base is on Base mainnet (chain 8453), with real USDC.
- The hub is `gamma-rails-clone`: a copy of Bittensor's state, on its own chain.
- Test keys hold every role. So the caps are small: 100 dollars in escrow, 20 dollars a
  message, 50 dollars an hour.

Do the steps in their order. Each command is one line that you can copy.

## Words

- **Hub**: the chain of Bittensor that settles every order. Here: the copy.
- **Portal**: the contract on Base that takes an order and carries out the hub's answer.
- **Vault**: the contract on Base that holds the USDC.
- **Gateway**: the contract on the hub's EVM that hands messages to the hub and back.
- **Transport**: the contracts and programs that carry a message between the chains
  (Hyperlane). Its contract on each chain is the **Mailbox**.
- **Bridge signer**: a program that signs what a Mailbox sent. A message passes with the
  signatures of 3 of the 4 signers.
- **Relayer**: a program that delivers a signed message to the other chain.
- **Keeper**: a program that hands the hub's messages to the transport.
- **Safe**: a multisig contract. Here 2 of 3 owners sign. It is the admin.
- **Timelock**: a contract that makes the admin wait 48 hours before a change.
- **Guardian**: a key that can pause the portal at once, and do nothing else.
- **Label**: the text that the portal puts before each token's name: `TEST unofficial`.
- **Root**: the account that can change the hub. On the copy it is `//Alice`, a
  development key that everyone knows.

## The two machines

| Machine | What it is | What it holds |
| --- | --- | --- |
| **The box** | `gamma-rails-clone`, user `const`. The hub's node is at `127.0.0.1:9944`. | The keys of the signers, the relayer, the keeper, the guardian and the owners. The script makes them there. |
| **Your machine** | The machine with your funded key. | One key file: an account with ETH on Base. |

The box already serves `https://3-135-206-31.sslip.io` from `127.0.0.1:3000`, and
`wss://3-135-206-31.sslip.io/rpc` from `127.0.0.1:9944`. The pilot's page listens on
`127.0.0.1:3000` only.

Each machine keeps the pilot's state in `~/rails-pilot`. Nothing of it is in the
repository.

## What you need

On both machines: `git`, [`uv`](https://docs.astral.sh/uv/), Node.js 24 with `npm`,
[Foundry](https://getfoundry.sh) (`forge`, `anvil`), and Rust (`cargo`, from
[rustup](https://rustup.rs)) with a C compiler. Rust is for one thing: the SDK's core is
a Rust package of this repository, and `uv` compiles it once, in about five minutes. The
box also needs Docker with its compose plugin. Step 1 checks all of this and says what
is missing.

On your machine, one account on Base with:

- **0.02 ETH or more**, for the deployment. The deployment costs about 0.001 ETH in gas
  at the fees of 3 December 2026, and it gives 0.0085 ETH to the pilot's accounts for
  their gas.
- **45 USDC or more**, for the pool's first liquidity (30) and the smoke test (9).

The same account can do both. Put its private key, in hex, in a file that only you can
read:

```bash
mkdir -p ~/rails-pilot && chmod 700 ~/rails-pilot
install -m 600 /dev/null ~/rails-pilot/funded.key && nano ~/rails-pilot/funded.key
```

## Step 1. The box: get the code

```bash
ssh const@3.135.206.31
```

```bash
sudo systemctl disable --now bridge-site-placeholder.service
```

```bash
git clone --branch cursor/canonical-rails-6784 https://github.com/RaoFoundation/subtensor.git ~/subtensor
```

```bash
cd ~/subtensor && scripts/rails/pilot/pilot.sh tools
```

`tools` says what the machine lacks, and how to install it. Run it again until it says
that the machine has what the pilot needs.

## Step 2. The box: the keys and the hub's side

```bash
cd ~/subtensor && scripts/rails/pilot/pilot.sh keys
```

This makes twelve keys in `~/rails-pilot/keys`: four signers, three owners, the relayer,
the keeper, the guardian, and two for the hub's contracts. It prints their addresses.

```bash
scripts/rails/pilot/pilot.sh hub
```

This takes about ten minutes. It does three things on the hub:

1. Root's account gives the pilot's accounts TAO for gas.
2. It deploys the transport: a Mailbox of the pilot's own.
3. It deploys the gateway and its timelock.

It writes `~/rails-pilot/box.json`: addresses, and no key.

## Step 3. Your machine: the side of Base

```bash
git clone --branch cursor/canonical-rails-6784 https://github.com/RaoFoundation/subtensor.git ~/subtensor
```

```bash
cd ~/subtensor && scripts/rails/pilot/pilot.sh tools
```

```bash
scp const@3.135.206.31:rails-pilot/box.json ~/rails-pilot/box.json
```

First a rehearsal on a fork: a copy of Base on your machine. It sends nothing to Base,
and it says what the deployment costs at the fees of that moment.

```bash
scripts/rails/pilot/pilot.sh base --key-file ~/rails-pilot/funded.key --box ~/rails-pilot/box.json --fork
```

Then the deployment itself. It takes about five minutes.

```bash
scripts/rails/pilot/pilot.sh base --key-file ~/rails-pilot/funded.key --box ~/rails-pilot/box.json --broadcast
```

It deploys the Safe, the transport, the timelock, the vault and the portal. It gives the
transport to the timelock. It gives the relayer, the signers, the guardian and the
portal their ETH. Then it reads everything back from Base and stops if a value is not
what `pilot.toml` says. It writes `~/rails-pilot/base.json`.

If it stops half way, run the same command again: it goes on where it stopped.

```bash
scp ~/rails-pilot/base.json const@3.135.206.31:base.json
```

A public endpoint of Base can be slow. To use your own, add `--rpc-url URL` to the two
`base` commands.

## Step 4. The box: the services, and root's calls

```bash
cd ~/subtensor && scripts/rails/pilot/pilot.sh services ~/base.json
```

This reads the addresses of Base. It writes what the services read, under
`~/rails-pilot`: the signers' and the relayer's settings, and the page's.

```bash
scripts/rails/pilot/pilot.sh up
```

This starts nine containers (four signers for each chain, one relayer) and the keeper.

```bash
scripts/rails/pilot/pilot.sh connect
```

This sends root's calls, in this order. It waits where a call sends a message to Base:
the services carry it. It takes about ten minutes.

| Call | Signed by | What it sets |
| --- | --- | --- |
| `Tusd.set_bridge`, `Tusd.set_bridge_enabled` | root | Bridge 8453 is the portal on Base. It mints at most 100 tUSD, and 50 in 300 blocks. |
| `Balances.transfer_keep_alive`, `Rails.set_gateway` | root's account, root | The gateway's account exists, and it is the gateway. |
| `Rails.set_message_reserve`, `Rails.fund_messages` | root, root's account | The hub sets 0.001 TAO aside for each message, and the bridge's account holds 5 TAO for them. |
| `Rails.set_max_order_slots` | root | The portal can have 16 orders on their way. |
| `Rails.set_bridge_limits` | root | The limits of Base: 100 dollars in escrow, 20 a message, 50 an hour, deposits of 1 dollar or more. |
| `CanonicalPool.set_enabled`, `CanonicalPool.set_swap_caps` | root | The pool is open. One swap may pay in half of a reserve. |
| `Rails.register_token`, `Rails.set_tao_cap` | root | Canonical TAO on Base, at most 2 TAO. |
| `Rails.open_market`, `Rails.list_market` | root | A market for subnets 64 and 51. The portal creates their tokens. |
| `SubtensorModule.set_service` through `Sudo.sudo_as` | root, as the subnet's owner | A service on each subnet that takes credits. |
| `Rails.set_basket_rules`, `Rails.set_basket_token_code` | root | The hub opens the basket of every root validator by itself and lists it on Base. The portal creates the tokens. |

The bridge signers are not named on the hub. They are in the security module of each
Mailbox, which the two deployments created with the signers' addresses.

You can run `connect` again: it skips what is done.

## Step 5. The pool's first liquidity

The pool needs tUSD and TAO. tUSD exists only for USDC in the vault, so the first tUSD
crosses the bridge. On your machine:

```bash
cd ~/subtensor && scripts/rails/pilot/pilot.sh seed --key-file ~/rails-pilot/funded.key
```

This deposits 30 USDC in two orders. They become 30 tUSD at root's account on the hub.
Then, on the box:

```bash
cd ~/subtensor && scripts/rails/pilot/pilot.sh pool
```

Root's account puts the 30 tUSD into the pool, with TAO at the hub's price.

The pool prices credits by its average price over 300 blocks. So an order for credits
settles only when the pool is one hour old. Before that the hub refunds it.

## Step 6. The box: the page

```bash
cd ~/subtensor && scripts/rails/pilot/pilot.sh site
```

This installs the website's packages, builds the page for the pilot's contracts, and
starts it on `127.0.0.1:3000`. It takes about ten minutes the first time.

Open `https://3-135-206-31.sslip.io`. The page says **TEST / unofficial** at its top.

## Step 7. The smoke test

On your machine:

```bash
cd ~/subtensor && scripts/rails/pilot/pilot.sh smoke --key-file ~/rails-pilot/funded.key
```

It does five steps, and checks on both chains what each order did:

| Step | What moves | What you see |
| --- | --- | --- |
| `tusd` | 2 USDC become 2 tUSD at root's account on the hub. | The command that turns them back. |
| `alpha` | 2 USDC to tUSD to TAO to the alpha of subnet 64, as a token on Base. Then the token back to USDC. | The token that arrived, and the USDC that came back. |
| `credits` | 2 USDC to tUSD to TAO to alpha to credits at a service of subnet 51: the whole path. | The credits. In the pool's first hour: a refund, and the reason. |
| `basket` | 2 USDC to the token of the validator basket, and back. | The token, and the USDC that came back. |
| `refund` | 1 USDC with a minimum that the hub cannot meet. | All of the USDC back. |

One order takes two to four minutes. To run one step: add `--only credits`. To move one
dollar: add `--amount 1`.

The `tusd` step prints a command for the box. It turns the tUSD back into USDC:

```bash
cd ~/subtensor && scripts/rails/pilot/pilot.sh redeem 0xYOUR_ADDRESS 2
```

## Step 8. Click through it

Open `https://3-135-206-31.sslip.io` in a browser with MetaMask or Coinbase Wallet.

The page is one card: a "Sell" box, a "Buy" box, and one button.

1. **Connect.** Press "Connect wallet". If the browser has more than one wallet, the
   page lists them. The wallet switches to Base.
2. **Choose.** Press the token in the "Buy" box. The list has:
   - `TEST-TAO`: canonical TAO.
   - `TEST-CHUTES` and `TEST-LIUM`: the alpha of subnets 64 and 51.
   - `TEST-BETA`: the validator basket.
   - "Chutes credits" and "lium.io credits": credits at a service.
   - `tUSD`: tUSD at an account on Bittensor. Paste the account's address in
     "Receive at".
3. **Buy.** Type an amount in the "Sell" box. The "Buy" box shows what you get. Press
   "Swap".
4. **Sell.** Press the arrow between the two boxes. Now the token is in the "Sell" box,
   and you get USDC. Credits and tUSD stay on Bittensor: the page does not sell them.
5. **See a refund.** Press "Details" under the button. In "Receive at least", type a
   number that is more than the price. The hub then undoes the order, and all of your
   USDC comes back.

Under the card, the page shows where the order is: sent, settled on Bittensor, paid to
your wallet.

A purchase needs two confirmations in the wallet: one lets the vault take the amount,
one sends the order. A sale needs one.

What the page can tell you:

| The page says | Why |
| --- | --- |
| "The amount is too large for the pool right now." | The order is more than half of the pool's reserve. With 30 dollars in the pool, stay below about 15. |
| "The bridge has reached its hourly limit." | The chain's 50 dollars an hour are used. They refill over an hour. |
| "The amount is too small to settle." | A basket stakes with three validators, and each part must be 0.002 TAO or more. Buy 1 dollar or more. |
| "The pool is too new to price credits." | The pool is less than one hour old. |
| "The bridge is busy." | The portal has no order slot. The keeper asks the hub for more: wait a minute. |

## Operate it

All on the box, from `~/subtensor`:

```bash
scripts/rails/pilot/pilot.sh status
```

It shows what each account holds, the portal's slots, limits and escrow, and the pool.

```bash
scripts/rails/pilot/pilot.sh logs
```

```bash
scripts/rails/pilot/pilot.sh logs relayer 100
```

**Pause.** The guardian stops the portal at once: it takes no order and no message.

```bash
scripts/rails/pilot/pilot.sh pause
```

**Resume.** Only the timelock resumes. Two owners schedule it, and execute it 48 hours
later.

```bash
scripts/rails/pilot/pilot.sh resume --schedule
```

```bash
scripts/rails/pilot/pilot.sh resume --execute
```

**Stop the services.** The contracts and the keys stay as they are.

```bash
scripts/rails/pilot/pilot.sh down
```

**Top up.** The relayer pays the gas of every delivery. If `status` shows that it is
low, send ETH on Base, or TAO on the hub, to its address.

## What the pilot does not protect

Read this before you send money.

- **Root on the copy is a public key.** Anyone who reaches the copy's RPC can sign as
  `//Alice`. That account can take what is in escrow: at most 100 USDC, and at most 50
  in an hour (the vault's rate).
- **The keys are files on the box.** Whoever reads `~/rails-pilot/keys` holds the
  signers: three of them can mint the pilot's tokens without limit, and release the
  escrow at the vault's rate. The tokens say `TEST` and have no value.
- **The admin is slow by design.** A change to the portal waits 48 hours. To end the
  pilot fast: `pause`.
- **The hub's price stands still.** The copy keeps the TAO price that mainnet had when
  the copy was made.

## What each step wrote

| File | Machine | What it is |
| --- | --- | --- |
| `~/rails-pilot/keys/*.key` | the box | The twelve keys. Mode 600. |
| `~/rails-pilot/box.json` | the box, your machine | The accounts' addresses, and the hub's contracts. |
| `~/rails-pilot/base.json` | your machine, the box | The contracts on Base. |
| `~/rails-pilot/base.state.json`, `hub.state.json` | where it ran | What a deployment has done, so that a second run goes on. |
| `~/rails-pilot/agents/` | the box | The signers' and the relayer's settings. Mode 600 where a key is in them. |
| `~/rails-pilot/site.env` | the box | The page's settings. |
| `~/rails-pilot/logs/` | both | The logs of each step. |
| `~/subtensor/website/apps/bittensor-website/.next/` | the box | The built page. |
| `/etc/systemd/system/rails-pilot-keeper.service`, `rails-pilot-site.service` | the box | The two services that are not containers. |

## The settings

`scripts/rails/pilot/pilot.toml` has every number of the pilot, and the source of every
outside address. To change one on a machine, write it in `~/rails-pilot/local.toml`.
For example, your own endpoint of Base for the signers and the relayer:

```toml
[base]
rpc = ["https://YOUR-ENDPOINT"]
```

Write that file before `pilot.sh services`.

## Rehearse it without money

`scripts/rails/pilot/pilot.sh base ... --fork` rehearses the side of Base alone. The
whole pilot was rehearsed on one machine with a fork of Base mainnet as Base and a local
chain as the hub: the same commands, the same compose file, and the page in a browser.

<script lang="ts">
  // A question from ssh while connecting (#312): a password or passphrase, or whether to trust a
  // server whose host key isn't known yet. The answer goes back to ssh through Omega's askpass.
  import { tick } from "svelte";
  import { ssh, answerPrompt } from "../lib/remote/ssh.svelte";
  import { t } from "../lib/i18n/index.svelte";

  let secret = $state("");
  let input: HTMLInputElement | undefined = $state();
  let sheet: HTMLDivElement | undefined = $state();
  const p = $derived(ssh.prompts[0] ?? null);

  $effect(() => {
    if (!p) return;
    secret = "";
    tick().then(() => (p.confirm ? sheet?.focus() : input?.focus()));
  });

  function answer(ok: boolean) {
    if (!p) return;
    answerPrompt(p.req, ok ? (p.confirm ? "yes" : secret) : null);
    secret = "";
  }

  function onKey(e: KeyboardEvent) {
    if (e.key === "Escape") { e.preventDefault(); answer(false); }
    else if (e.key === "Enter") { e.preventDefault(); answer(true); }
  }
</script>

{#if p}
  <div class="backdrop" role="presentation">
    <div class="sheet" role="dialog" aria-modal="true" tabindex="-1" bind:this={sheet} onkeydown={onKey}>
      <h2>{p.confirm ? t("remote.hostKeyTitle") : t("remote.secretTitle", { name: p.conn })}</h2>
      {#if p.retry}<p class="retry">{t("remote.wrongPassword")}</p>{/if}
      <pre class="prompt">{p.prompt.trim()}</pre>
      {#if !p.confirm}
        <input type="password" bind:this={input} bind:value={secret} autocomplete="off" spellcheck="false" />
      {/if}
      <div class="buttons">
        <button class="btn" onclick={() => answer(false)}>{t("common.cancel")}</button>
        <button class="btn primary" onclick={() => answer(true)}>{p.confirm ? t("remote.trust") : t("common.ok")}</button>
      </div>
    </div>
  </div>
{/if}

<style>
  .backdrop { position: fixed; inset: 0; z-index: 120; display: grid; place-items: center; background: var(--scrim); }
  .sheet {
    width: min(480px, calc(100vw - 32px));
    padding: 22px 24px 24px;
    border-radius: 28px;
    background: var(--glass-strong);
    backdrop-filter: var(--blur);
    box-shadow: var(--glass-highlight), 0 30px 80px rgba(0, 0, 0, 0.7);
    outline: none;
  }
  h2 { margin: 0 0 12px 4px; font-size: 16px; font-weight: 650; }
  .prompt { margin: 0 4px 14px; font-family: var(--mono); font-size: 12px; color: var(--label-2); white-space: pre-wrap; overflow-wrap: anywhere; max-height: 200px; overflow: auto; }
  input { width: 100%; margin-bottom: 16px; }
  .retry { margin: 0 4px 10px; font-size: 12.5px; color: var(--red); }
  .buttons { display: flex; justify-content: flex-end; gap: 8px; }
</style>

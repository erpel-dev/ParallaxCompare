<script lang="ts">
  import type { ImageView } from "./api";

  let { image }: { image: ImageView } = $props();

  type Mode = "side" | "overlay" | "blink";
  let mode = $state<Mode>("side");
  let showMask = $state(true);
  /** The scale the images are drawn at; null fits them to the window, small ones enlarged. */
  let zoom = $state<number | null>(null);
  let areaW = $state(0);
  let areaH = $state(0);
  let blinkRight = $state(false);

  // One scale for both sides, so they stay comparable.
  const fitScale = $derived.by(() => {
    const shown = mode === "overlay" ? [image.left] : [image.left, image.right];
    const w = Math.max(0, ...shown.map((s) => s?.width ?? 0));
    const h = Math.max(0, ...shown.map((s) => s?.height ?? 0));
    if (!w || !h || !areaW || !areaH) return 1;
    const cellW = (mode === "side" ? areaW / 2 : areaW) - 20;
    const cellH = areaH - 40;
    return Math.max(0.01, Math.min(64, cellW / w, cellH / h));
  });
  const scale = $derived(zoom ?? fitScale);
  const sizeOf = (side: { width: number; height: number } | null) =>
    side?.width ? `width: ${side.width * scale}px; height: ${side.height * scale}px` : undefined;
  /** Where a ring marks the differing area, in percent of the image: when it is too small on screen to see. */
  const ring = $derived.by(() => {
    const b = image.bounds;
    const side = image.left ?? image.right;
    if (!b || !side?.width || !side.height || Math.max(b[2], b[3]) * scale >= 16) return null;
    return { x: ((b[0] + b[2] / 2) / side.width) * 100, y: ((b[1] + b[3] / 2) / side.height) * 100 };
  });
  function zoomBy(factor: number) {
    zoom = Math.max(0.01, Math.min(64, scale * factor));
  }
  function onWheel(e: WheelEvent) {
    if (!e.ctrlKey) return;
    e.preventDefault();
    zoomBy(e.deltaY < 0 ? 1.25 : 0.8);
  }

  // Zoomed in, both sides scroll together.
  const cells: HTMLElement[] = $state([]);
  function syncScroll(i: number) {
    const [from, to] = [cells[i], cells[1 - i]];
    if (!from || !to) return;
    if (to.scrollLeft !== from.scrollLeft) to.scrollLeft = from.scrollLeft;
    if (to.scrollTop !== from.scrollTop) to.scrollTop = from.scrollTop;
  }

  $effect(() => {
    if (mode !== "blink") return;
    const timer = setInterval(() => (blinkRight = !blinkRight), 700);
    return () => clearInterval(timer);
  });

  const share = $derived(image.totalPixels ? (image.differentPixels / image.totalPixels) * 100 : 0);
</script>

<div class="panel">
  <div class="bar">
    {#each [["side", "Side by side"], ["overlay", "Difference"], ["blink", "Blink"]] as const as [id, label] (id)}
      <button class:on={mode === id} onclick={() => (mode = id)} disabled={id !== "side" && (!image.left || !image.right)}>{label}</button>
    {/each}
    <span class="sep"></span>
    <label title={mode === "side" ? "Outline the areas with differing pixels" : "Mark each differing pixel"}><input type="checkbox" bind:checked={showMask} disabled={!image.mask} /> {mode === "side" ? "Outline differences" : "Highlight differing pixels"}</label>
    <span class="zoom">
      <button class:on={zoom === null} onclick={() => (zoom = null)} title="Fit the images to the window">Fit</button>
      <button onclick={() => zoomBy(0.8)} title="Zoom out (Ctrl+wheel)">−</button>
      <button class:on={zoom === 1} onclick={() => (zoom = 1)} title="Actual size">{Math.round(scale * 100)} %</button>
      <button onclick={() => zoomBy(1.25)} title="Zoom in (Ctrl+wheel)">+</button>
    </span>
    <span class="summary">
      {#if image.totalPixels}
        {#if image.differentPixels === 0}
          All {image.totalPixels.toLocaleString()} pixels {image.note ? "of the first image " : ""}are identical.
        {:else}
          {image.differentPixels.toLocaleString()} of {image.totalPixels.toLocaleString()} pixels differ ({share < 0.01 ? "<0.01" : share.toFixed(2)} %)
          {#if image.bounds}· area {image.bounds[0]},{image.bounds[1]} {image.bounds[2]}×{image.bounds[3]}{/if}
        {/if}
      {/if}
    </span>
  </div>

  <div class="area" bind:clientWidth={areaW} bind:clientHeight={areaH} onwheel={onWheel}>
  {#if mode === "side"}
    <div class="sides">
      {#each [image.left, image.right] as side, i (i)}
        <div class="cell" bind:this={cells[i]} onscroll={() => syncScroll(i)}>
          {#if side}
            <div class="meta">{side.format}{side.width ? ` · ${side.width}×${side.height}` : ""}</div>
            <div class="stack" style={sizeOf(side)}>
              <img src={side.url} alt={i === 0 ? "left image" : "right image"} />
              {#if showMask && image.outline !== null && side.width}
                <!-- The differing areas outlined: the image stays visible however much differs. -->
                <svg class="outline" viewBox="0 0 {side.width} {side.height}" preserveAspectRatio="none" aria-hidden="true">
                  <path d={image.area} class="area" />
                  <path d={image.outline} class="edge" />
                </svg>
                {#if ring}<span class="ring" style:left="{ring.x}%" style:top="{ring.y}%" title="The differing area, small at this zoom"></span>{/if}
              {:else if showMask && image.mask}<img class="mask" src={image.mask} alt="" />{/if}
            </div>
          {:else}
            <div class="missing">missing on this side</div>
          {/if}
        </div>
      {/each}
    </div>
  {:else if image.left && image.right}
    <div class="single">
      <div class="meta">
        {mode === "blink" ? (blinkRight ? "Right" : "Left") : "Left, with the differing pixels of the right image highlighted"}
      </div>
      <!-- Blink shows each image at its own size, at the one scale. -->
      <div class="stack" style={sizeOf(mode === "blink" && blinkRight ? image.right : image.left)}>
        <img src={mode === "blink" && blinkRight ? image.right.url : image.left.url} alt="compared" class:dim={mode === "overlay"} />
        {#if mode === "overlay" && image.mask}<img class="mask strong" src={image.mask} alt="" />{/if}
      </div>
    </div>
  {/if}
  </div>
</div>

<style>
  .panel {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
  }
  .bar {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    align-items: center;
    padding: 6px 8px;
    border-bottom: 1px solid var(--line);
    background: var(--panel-2);
  }
  .bar label {
    display: flex;
    gap: 4px;
    align-items: center;
  }
  .summary {
    margin-left: auto;
    color: var(--dim);
  }
  .sides {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 1px;
    background: var(--line);
    flex: 1;
    min-height: 0;
  }
  .cell,
  .single {
    background: var(--bg);
    overflow: auto;
    padding: 8px;
    min-height: 0;
  }
  .single {
    flex: 1;
  }
  .meta {
    color: var(--dim);
    font-size: 12px;
    margin-bottom: 6px;
  }
  .stack {
    position: relative;
    display: inline-block;
    /* A checkerboard shows transparency. */
    background: repeating-conic-gradient(#8884 0% 25%, transparent 0% 50%) 0 0 / 16px 16px;
  }
  .stack img {
    display: block;
    image-rendering: pixelated;
  }
  .stack[style] img {
    width: 100%;
    height: 100%;
  }
  .area {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
  }
  .zoom {
    display: flex;
    gap: 2px;
  }
  .stack .mask {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    opacity: 0.55;
    pointer-events: none;
  }
  .stack .outline {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    pointer-events: none;
    overflow: visible;
  }
  .stack .ring {
    position: absolute;
    width: 28px;
    height: 28px;
    transform: translate(-50%, -50%);
    border: 2px solid #ff005a;
    border-radius: 50%;
    box-shadow: 0 0 0 1px rgb(255 255 255 / 0.7);
    pointer-events: none;
  }
  .outline .area {
    fill: #ff005a;
    fill-opacity: 0.1;
  }
  .outline .edge {
    fill: none;
    stroke: #ff005a;
    stroke-width: 2px;
    vector-effect: non-scaling-stroke;
  }
  .stack .mask.strong {
    opacity: 0.9;
  }
  .dim {
    opacity: 0.35;
  }
  .missing {
    color: var(--dim);
    padding: 40px;
    text-align: center;
  }
</style>

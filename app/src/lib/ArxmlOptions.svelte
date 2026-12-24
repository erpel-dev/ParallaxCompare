<script lang="ts">
  // The details of ARXML files that a comparison can leave out, for an Options panel.
  import type { ArxmlIgnore } from "./api";

  let {
    ignore = $bindable(),
    disabled = false,
    affects = "",
    onChange,
  }: { ignore: ArxmlIgnore; disabled?: boolean; affects?: string; onChange: () => void } = $props();

  const details: { key: keyof ArxmlIgnore; label: string; title: string }[] = [
    { key: "uuids", label: "UUIDs, timestamps, checksums", title: "The UUID, T and S attributes of any element, which tools write anew on export" },
    { key: "adminData", label: "Admin data", title: "ADMIN-DATA elements: language, document revisions and the data tools keep there (SDG)" },
    { key: "comments", label: "Comments", title: "XML comments" },
    {
      key: "referenceOrder",
      label: "Order of reference lists",
      title: "Lists that hold only references, such as FIBEX-ELEMENTS, are matched by target instead of position. The parts of an instance reference keep their order",
    },
  ];
</script>

<div class="field">
  <span>Ignore in AUTOSAR ARXML</span>
  {#each details as d (d.key)}
    <label title={d.title}>
      <input type="checkbox" bind:checked={ignore[d.key]} {disabled} onchange={onChange} /> {d.label}{#if affects}{" "}<small>{affects}</small>{/if}
    </label>
  {/each}
</div>

<style>
  .field {
    gap: 6px;
  }
  small {
    margin-left: auto;
    white-space: nowrap;
    color: var(--dim);
  }
</style>

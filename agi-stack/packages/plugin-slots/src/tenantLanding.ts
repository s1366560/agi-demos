/** A tenant overview landing is available only when a signed tenant page owns it. */
export function tenantLanding(
  tenant: string,
  candidates: readonly { enabled: boolean; projectId?: string | null; addresses: readonly string[] }[]
): string {
  const base = '/tenant/' + encodeURIComponent(tenant);
  const overview = base + '/overview';
  for (const entry of candidates) {
    if (!entry.enabled || entry.projectId) continue;
    const address = entry.addresses.find((item) => item.split(/[?#]/, 1)[0] === overview);
    if (address) return address;
  }
  return base + '/projects';
}

import type { PrincipalDto } from '@/generated/PrincipalDto';

// Mirrors PrincipalContext::has_permission for scheduling work. The server
// authenticates and authorizes each HTTP request and WS command independently.
export function principalPermission(principal: PrincipalDto | null, required: string) {
  if (!principal) return false;
  if (principal.role === 'superadmin' || ['local_ipc','system'].includes(principal.auth_method)) return true;
  return principal.permissions.some(p => p === required || (p.endsWith('*') && required.startsWith(p.slice(0,-1))));
}

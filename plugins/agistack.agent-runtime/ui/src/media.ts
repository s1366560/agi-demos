import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { useEffect, useState, type ReactNode } from 'react';

export function protectedAttachments(sdk:PluginUiSdk, error:string) {
  const path = (id:string) => '/attachments/'+encodeURIComponent(id);
  function Preview({id,children}:{id:string; children:(src?:string) => ReactNode}) {
    const [image,set] = useState<{id:string; src:string}>();
    useEffect(() => {
      const request = new AbortController();
      let src:string|undefined;
      void sdk.routes.fetchBlob?.(path(id),request.signal).then(blob => {
        if (request.signal.aborted || !/^image\/(png|jpeg|webp|gif)$/.test(blob.type)) return;
        src=URL.createObjectURL(blob);
        set({id,src});
      }).catch(() => { /* A failed read never falls back to an unauthenticated URL. */ });
      return () => {
        request.abort();
        if (src) URL.revokeObjectURL(src);
      };
    },[id]);
    return children(image?.id===id ? image.src : undefined);
  }
  return Object.assign((id:string)=>sdk.routes.url(path(id)), {
    Preview, download:(id:string,name:string)=>void download(sdk,path(id),name,error),
  });
}

/** Never navigate to a blob with the server's untrusted content type. */
export async function download(sdk:PluginUiSdk, path:string, name:string, error:string) {
  if (!sdk.routes.fetchBlob) return;
  try {
    const file=await sdk.routes.fetchBlob(path);
    const url=URL.createObjectURL(file.slice(0,file.size,'application/octet-stream'));
    try {
      const link=document.createElement('a');
      link.href=url;
      link.download=name;
      link.click();
    } finally {
      window.setTimeout(()=>URL.revokeObjectURL(url),1000);
    }
  } catch {
    sdk.ui.notify(error);
  }
}

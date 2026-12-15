/** The JSON data accepted by serde_json::Value, without host objects or callbacks. */
export type Json = null | boolean | number | string | readonly Json[] | { readonly [key: string]: Json };

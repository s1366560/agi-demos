import { createContext } from 'react';
import { createRecoveryContext } from '@agistack/plugin-ui-sdk';

export const { RecoveryProvider, useRecoveryStore, useRecovery } = createRecoveryContext();

export const PageActions = createContext<{
  changes:(dirty:boolean)=>void;
  copyDiagnostic:(value:string)=>Promise<void>;
} | undefined>(undefined);

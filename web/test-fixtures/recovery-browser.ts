import { readRecovery, writeRecovery, forgetDeletedSessionRecovery } from '../src/recovery';

Object.assign(window, { readRecovery, writeRecovery, forgetDeletedSessionRecovery });

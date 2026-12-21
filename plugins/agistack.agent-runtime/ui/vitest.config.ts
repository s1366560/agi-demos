export default {
  test: {
    globals: true,
    environment: 'jsdom',
    poolOptions: {
      forks: { execArgv: ['--no-experimental-webstorage'] },
      threads: { execArgv: ['--no-experimental-webstorage'] },
    },
  },
};

/**
 * 工具箱 · GraphQL Playground（从 main.html 拆出）
 */
(function () {
    'use strict';

    let graphqlInitialized = false;

        async function openGraphQLPlayground() {
            await switchToView(graphqlPlaygroundContainer);
            if (graphqlInitialized) return;
            if (typeof window.GraphQLPlayground !== 'undefined') {
                window.GraphQLPlayground.init(graphqlPlaygroundContainer, {
                    endpoint: GRAPHQL_ENDPOINT,
                    tabs: [
                        {
                            name: '示例查询',
                            endpoint: GRAPHQL_ENDPOINT,
                            query: `query {
  heartbeat {
    status
    timestamp
    service
  }
}`,
                        }
                    ],
                    settings: {
                        'editor.fontSize': 13,
                        'editor.theme': 'light',
                        'editor.cursorShape': 'line',
                        'editor.reuseHeaders': true,
                        'tracing.hideTracingResponse': false,
                        'schema.polling.enable': true,
                        'schema.polling.interval': 60000
                    }
                });
                graphqlInitialized = true;
            }
        }

    window.MdToolbox = window.MdToolbox || {};
    window.MdToolbox.graphql = { open: openGraphQLPlayground };
})();

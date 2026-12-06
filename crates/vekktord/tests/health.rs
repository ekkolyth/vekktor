use laravel::testing::prelude::*;

#[laravel::test]
async fn the_health_route_answers(app: Application) {
    app.get("/up").await.assert_ok();
}
